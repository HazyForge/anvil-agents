//! Central Hybrid Inter-Agent Router / Switchboard (`agent_router`) & Unified Agent Entity Directory.
//!
//! Gives Anvil Agents one canonical live registry of every agent entity in the cluster
//! (control-plane buildings, Efficiency Architect, per-project Project Managers & Builders,
//! Shared Agent Hall specialists/triers/producers, and custom forged entities) and brokers
//! inter-agent messages via:
//! 1. **Direct 0-LLM Directory Routing** when `target_entity_id` is explicitly provided.
//! 2. **Smart Capability Routing** when `target_entity_id` is omitted: prefers **System One /
//!    Decisions API** (`gemini-decision-2` / `jev-latest`) over the live Directory candidates when
//!    configured, with fast deterministic capability/keyword fallback so zero-LLM offline tests and
//!    degraded networks still route cleanly.
//! 3. Hard loop & cycle guardrails (`MAX_INTER_AGENT_HOPS = 3`, `visited_chain` cycle detection,
//!    and `AgentPrivilege::RouteInterAgentComms` enforcement).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anvil_categorizer::{
    GoalDirectorRequest, QuotaStrategistRequest, SLOT_ASIDE_ADVISOR, SLOT_CATEGORIZER,
    SLOT_EFFICIENCY_ARCHITECT, SLOT_GOAL_DIRECTOR, SLOT_HUMAN_TRIER, SLOT_INBOX_STEWARD,
    SLOT_LANE_Q, SLOT_LANE_UNSURE, SLOT_OUTBOUND_COMPOSER, SLOT_QUOTA_STRATEGIST, SLOT_SYSTEM_OPS,
    SystemOpsRequest, project_manager_slot,
};
use anvil_projects::{
    AgentKind, AgentOrigin, AgentProfile, HarnessKind, ProjectId, ProjectSignalPacket,
    ProjectSignalSourceKind,
};
use anvil_protocol::{
    AgentDirectoryDto, AgentEntityDescriptorDto, AgentPrivilege, AutonomyTier, ChangeEvidence,
    CreateCustomEntityRequestDto, InterAgentMessageDto, InterAgentRouteRequestDto, SettingActor,
    SettingAddress, SettingScope,
};
use anvil_tools::HarnessFactoryId;
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use crate::autonomy::AutonomyEngine;
use crate::efficiency_architect::EfficiencyArchitectRequest;
use crate::runtime::AnvilRuntime;

const META_INTER_AGENT_COMMS_JSON: &str = "entities:inter_agent_comms_json";
const MAX_RETAINED_COMMS: usize = 200;
pub const MAX_INTER_AGENT_HOPS: u8 = 3;

static COMMS_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

fn comms_lock() -> &'static Mutex<()> {
    COMMS_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Default)]
struct SpanStats {
    runs: usize,
    errors: usize,
    running: bool,
    total_input: u64,
    total_cached: u64,
    total_tokens: u64,
    last_active: Option<chrono::DateTime<Utc>>,
}

/// Build the complete live [`AgentDirectoryDto`] covering every agent entity known to this daemon.
pub async fn build_agent_directory(runtime: &AnvilRuntime) -> AgentDirectoryDto {
    let now = Utc::now();
    let active_overrides: HashMap<String, anvil_protocol::PromptOverrideDto> = runtime
        .prompt_overrides()
        .list_active()
        .into_iter()
        .map(|o| (o.prompt_id.clone(), o))
        .collect();

    // Aggregate recent execution span telemetry per building_id for live HUD stats.
    let mut stats_by_building: HashMap<String, SpanStats> = HashMap::new();
    if let Ok(spans) = runtime.store().directory_execution_spans(25) {
        for s in spans {
            let entry = stats_by_building.entry(s.building_id.clone()).or_default();
            entry.runs += 1;
            if s.status.eq_ignore_ascii_case("error") || s.status.eq_ignore_ascii_case("failed") {
                entry.errors += 1;
            }
            if s.status.eq_ignore_ascii_case("running") {
                entry.running = true;
            }
            entry.total_input = entry.total_input.saturating_add(s.input_tokens);
            entry.total_cached = entry.total_cached.saturating_add(s.cached_input_tokens);
            entry.total_tokens = entry
                .total_tokens
                .saturating_add(s.input_tokens.saturating_add(s.output_tokens));
            if entry.last_active.is_none_or(|prev| s.started_at > prev) {
                entry.last_active = Some(s.started_at);
            }
        }
    }

    let mut entities: Vec<AgentEntityDescriptorDto> = Vec::new();

    // 1. Canonical Control-Plane & Efficiency Architect buildings.
    struct BuiltinSpec {
        entity_id: &'static str,
        display_name: &'static str,
        category: &'static str,
        role_id: &'static str,
        building_id: &'static str,
        backing_project_id: Option<&'static str>,
        icon_glyph: &'static str,
        accent_color: &'static str,
        description: &'static str,
        model_slot: &'static str,
        factory: Option<HarnessFactoryId>,
        capabilities: &'static [&'static str],
        prompt_ids: &'static [&'static str],
    }

    let builtins = [
        BuiltinSpec {
            entity_id: "efficiency_architect",
            display_name: "Efficiency Architect",
            category: "efficiency_architect",
            role_id: "efficiency_architect",
            building_id: "efficiency_architect",
            backing_project_id: Some("anvil-agents"),
            icon_glyph: "EFF",
            accent_color: "#10b981",
            description: "Fleet performance, prompt alignment & self-improvement architect backed by `anvil-agents`. Diagnoses cache misses, context bloat, and recurring errors alongside System Ops.",
            model_slot: SLOT_EFFICIENCY_ARCHITECT,
            factory: Some(HarnessFactoryId::EfficiencyArchitect),
            capabilities: &[
                "efficiency",
                "performance",
                "token_audit",
                "cache_optimization",
                "prompt_patching",
                "self_improvement",
                "error_diagnosis",
                "entity_forge",
            ],
            prompt_ids: &["efficiency_architect"],
        },
        BuiltinSpec {
            entity_id: "aside_advisor",
            display_name: "Chat Aside Advisor",
            category: "control_plane",
            role_id: "aside_advisor",
            building_id: "aside_advisor",
            backing_project_id: Some("anvil-agents"),
            icon_glyph: "ASD",
            accent_color: "#a78bfa",
            description: "Omniscient read-only side-discussion advisor embedded in Desktop, Mobile, and Studio chat with live state + codebase/git inspection and zero side effects.",
            model_slot: SLOT_ASIDE_ADVISOR,
            factory: Some(HarnessFactoryId::AsideAdvisor),
            capabilities: &[
                "aside_discussion",
                "read_only_code_inspection",
                "live_state_explainer",
                "quota_analysis",
                "conflict_diagnosis",
                "git_inspection",
            ],
            prompt_ids: &["aside_advisor"],
        },
        BuiltinSpec {
            entity_id: "system_ops",
            display_name: "System Ops & Cluster Gate",
            category: "control_plane",
            role_id: "system_ops",
            building_id: "lane_ops",
            backing_project_id: None,
            icon_glyph: "OPS",
            accent_color: "#38bdf8",
            description: "Manages cluster nodes, peer mesh, browser handoffs, host diagnostics, Composable Contexts, and Global Scheduler.",
            model_slot: SLOT_SYSTEM_OPS,
            factory: Some(HarnessFactoryId::SystemOps),
            capabilities: &[
                "cluster",
                "nodes",
                "mesh",
                "diagnostics",
                "browser",
                "oauth",
                "scheduler",
                "contexts",
                "ops_code",
            ],
            prompt_ids: &["system_ops", "browser_ops"],
        },
        BuiltinSpec {
            entity_id: "quota_strategist",
            display_name: "Quota Strategist & Model Expert",
            category: "control_plane",
            role_id: "quota_strategist",
            building_id: "quota_strategist",
            backing_project_id: None,
            icon_glyph: "QTA",
            accent_color: "#f59e0b",
            description: "Weekly quota pacing autopilot, over-burn conservation, empirical model verification, and fleet model assignment.",
            model_slot: SLOT_QUOTA_STRATEGIST,
            factory: Some(HarnessFactoryId::QuotaStrategist),
            capabilities: &[
                "quotas",
                "pacing",
                "burn_rate",
                "model_routing",
                "model_verification",
                "model_expertise_kb",
            ],
            prompt_ids: &[
                "quota_strategist",
                "probe_categorizer",
                "probe_communicator",
                "probe_builder_audit",
                "probe_control_plane",
            ],
        },
        BuiltinSpec {
            entity_id: "goal_director",
            display_name: "Goal Director AI",
            category: "control_plane",
            role_id: "goal_director",
            building_id: "goal_director",
            backing_project_id: None,
            icon_glyph: "GOL",
            accent_color: "#a855f7",
            description: "Stewards studio-wide Global Goals (finite milestones and ongoing evergreen initiatives) above project stacks.",
            model_slot: SLOT_GOAL_DIRECTOR,
            factory: Some(HarnessFactoryId::GoalDirector),
            capabilities: &["global_goals", "milestones", "evergreen_goals", "strategy"],
            prompt_ids: &["goal_director"],
        },
        BuiltinSpec {
            entity_id: "categorizer",
            display_name: "Categorizer / Belt Router",
            category: "control_plane",
            role_id: "categorizer",
            building_id: "belt",
            backing_project_id: None,
            icon_glyph: "CAT",
            accent_color: "#22d3ee",
            description: "Segments incoming chat bursts into atomic typed clauses and routes them deterministically (supports System One Decisions API / Jev).",
            model_slot: SLOT_CATEGORIZER,
            factory: Some(HarnessFactoryId::Categorizer),
            capabilities: &["routing", "burst_cutting", "decisions_api", "project_discovery"],
            prompt_ids: &["categorizer", "decisions_router", "discovery"],
        },
        BuiltinSpec {
            entity_id: "outbound_composer",
            display_name: "Outbound Bus Composer",
            category: "control_plane",
            role_id: "outbound_composer",
            building_id: "outbound_bus",
            backing_project_id: None,
            icon_glyph: "OUT",
            accent_color: "#34d399",
            description: "Coalesces verified agent facts, queue receipts, blockers, and questions into grounded human chat updates.",
            model_slot: SLOT_OUTBOUND_COMPOSER,
            factory: Some(HarnessFactoryId::OutboundComposer),
            capabilities: &["outbound_chat", "receipts", "communication"],
            prompt_ids: &["outbound_composer"],
        },
        BuiltinSpec {
            entity_id: "general_q",
            display_name: "General Q&A AI",
            category: "control_plane",
            role_id: "general_q",
            building_id: "lane_q",
            backing_project_id: None,
            icon_glyph: "Q&A",
            accent_color: "#60a5fa",
            description: "Answers general technical questions and non-mutating cross-project status queries from GlobalProjectContext.",
            model_slot: SLOT_LANE_Q,
            factory: Some(HarnessFactoryId::GeneralQ),
            capabilities: &["general_qa", "project_status", "chat_archive_search"],
            prompt_ids: &["general_q", "project_question"],
        },
        BuiltinSpec {
            entity_id: "lookback",
            display_name: "Lookback ? Clarifier",
            category: "control_plane",
            role_id: "lookback",
            building_id: "lane_unsure",
            backing_project_id: None,
            icon_glyph: "ASK",
            accent_color: "#fbbf24",
            description: "Drafts crisp clarification cards and interactive options before ambiguous work mutates project state.",
            model_slot: SLOT_LANE_UNSURE,
            factory: Some(HarnessFactoryId::Lookback),
            capabilities: &["clarification", "disambiguation", "structured_questions"],
            prompt_ids: &["lookback"],
        },
        BuiltinSpec {
            entity_id: "inbox_steward",
            display_name: "Inbox Steward AI",
            category: "control_plane",
            role_id: "inbox_steward",
            building_id: "inbox_steward",
            backing_project_id: None,
            icon_glyph: "INB",
            accent_color: "#f472b6",
            description: "Event-driven Execution Inbox curator collapsing duplicate prompts, bundling noise, and enforcing Inbox Laws.",
            model_slot: SLOT_INBOX_STEWARD,
            factory: Some(HarnessFactoryId::InboxSteward),
            capabilities: &["inbox_curation", "deduplication", "attention_triage"],
            prompt_ids: &["inbox_steward"],
        },
        BuiltinSpec {
            entity_id: "human_trier",
            display_name: "Human Trier QA",
            category: "control_plane",
            role_id: "human_trier",
            building_id: "human_trier",
            backing_project_id: None,
            icon_glyph: "QA",
            accent_color: "#fb923c",
            description: "Black-box human software tester driving live UIs/CLIs and docking visual Feedback Packets at Project Managers.",
            model_slot: SLOT_HUMAN_TRIER,
            factory: Some(HarnessFactoryId::HumanTrier),
            capabilities: &["qa", "black_box_testing", "visual_inspection", "browser_testing"],
            prompt_ids: &["human_trier"],
        },
    ];

    for spec in builtins {
        let stats = stats_by_building
            .get(spec.building_id)
            .or_else(|| stats_by_building.get(spec.entity_id));
        let prompt_ids: Vec<String> = spec.prompt_ids.iter().map(|s| (*s).to_string()).collect();
        let has_override = prompt_ids.iter().any(|p| active_overrides.contains_key(p));
        let pinned = prompt_ids
            .iter()
            .any(|p| active_overrides.get(p).is_some_and(|o| o.pinned_by_operator));
        let mut tools: Vec<String> = spec
            .factory
            .map(|f| f.catalog().iter().map(|d| d.name.to_string()).collect())
            .unwrap_or_default();
        let attached_tools = runtime.attached_tools().list_for_entity(spec.entity_id);
        for at in &attached_tools {
            if at.enabled && !tools.contains(&at.tool_name) {
                tools.push(at.tool_name.clone());
            }
        }
        let privileges = runtime
            .prompt_overrides()
            .resolve_privileges(spec.entity_id, &[]);

        entities.push(AgentEntityDescriptorDto {
            entity_id: spec.entity_id.to_string(),
            display_name: spec.display_name.to_string(),
            category: spec.category.to_string(),
            role_id: spec.role_id.to_string(),
            building_id: spec.building_id.to_string(),
            project_id: None,
            backing_project_id: spec.backing_project_id.map(str::to_string),
            custom_profile_id: None,
            icon_glyph: spec.icon_glyph.to_string(),
            accent_color: spec.accent_color.to_string(),
            description: spec.description.to_string(),
            model_slot: Some(spec.model_slot.to_string()),
            effective_model: runtime.effective_building_model_name(spec.model_slot),
            harness: Some("harness-core".to_string()),
            privileges,
            capabilities: spec.capabilities.iter().map(|s| (*s).to_string()).collect(),
            tools,
            attached_tools,
            skills: Vec::new(),
            process_contexts: Vec::new(),
            prompt_ids,
            has_prompt_override: has_override,
            prompt_pinned_by_operator: pinned,
            live_status: status_from_stats(stats, true),
            recent_runs: stats.map(|s| s.runs).unwrap_or(0),
            recent_errors: stats.map(|s| s.errors).unwrap_or(0),
            avg_cache_hit_pct: cache_pct_from_stats(stats),
            total_recent_tokens: stats.map(|s| s.total_tokens).unwrap_or(0),
            last_active_at: stats.and_then(|s| s.last_active),
            removable: false,
        });
    }

    // 2. Per-Project Project Managers & Coding Builders.
    if let Ok(projects) = runtime.registry().list_projects().await {
        let pm_tools: Vec<String> = HarnessFactoryId::ProjectManager
            .catalog()
            .iter()
            .map(|d| d.name.to_string())
            .collect();
        for proj in projects {
            let pid = proj.id.as_str().to_string();
            let pm_entity_id = format!("project_manager:{pid}");
            let pm_building_id = format!("project:{pid}");
            let pm_slot = project_manager_slot(&pid);
            let pm_stats = stats_by_building.get(&pm_building_id);
            let pm_prompt_ids = vec!["project_manager".to_string(), "readonly_pm".to_string()];
            let pm_has_ov = pm_prompt_ids.iter().any(|p| active_overrides.contains_key(p));
            let pm_pinned = pm_prompt_ids
                .iter()
                .any(|p| active_overrides.get(p).is_some_and(|o| o.pinned_by_operator));

            let pm_attached_tools = runtime.attached_tools().list_for_entity(&pm_entity_id);
            let mut this_pm_tools = pm_tools.clone();
            for at in &pm_attached_tools {
                if at.enabled && !this_pm_tools.contains(&at.tool_name) {
                    this_pm_tools.push(at.tool_name.clone());
                }
            }

            entities.push(AgentEntityDescriptorDto {
                entity_id: pm_entity_id.clone(),
                display_name: format!("PM · {}", proj.name),
                category: "project_manager".to_string(),
                role_id: "project_manager".to_string(),
                building_id: pm_building_id,
                project_id: Some(pid.clone()),
                backing_project_id: None,
                custom_profile_id: None,
                icon_glyph: "PM".to_string(),
                accent_color: "#2dd4bf".to_string(),
                description: format!(
                    "Project Manager coordinating stack, leases, KB, and builders for `{pid}`."
                ),
                model_slot: Some(pm_slot.clone()),
                effective_model: runtime.effective_building_model_name(&pm_slot),
                harness: Some("harness-core".to_string()),
                privileges: runtime
                    .prompt_overrides()
                    .resolve_privileges(&pm_entity_id, &[]),
                capabilities: vec![
                    "project_management".to_string(),
                    "stack_planning".to_string(),
                    "kb_stewardship".to_string(),
                    pid.clone(),
                ],
                tools: this_pm_tools,
                attached_tools: pm_attached_tools,
                skills: Vec::new(),
                process_contexts: Vec::new(),
                prompt_ids: pm_prompt_ids,
                has_prompt_override: pm_has_ov,
                prompt_pinned_by_operator: pm_pinned,
                live_status: status_from_stats(pm_stats, true),
                recent_runs: pm_stats.map(|s| s.runs).unwrap_or(0),
                recent_errors: pm_stats.map(|s| s.errors).unwrap_or(0),
                avg_cache_hit_pct: cache_pct_from_stats(pm_stats),
                total_recent_tokens: pm_stats.map(|s| s.total_tokens).unwrap_or(0),
                last_active_at: pm_stats.and_then(|s| s.last_active),
                removable: false,
            });

            let bld_entity_id = format!("builder:{pid}");
            let bld_stats = stats_by_building.get(&bld_entity_id);
            let harness_str = proj.properties.preferred_harness.as_str().to_string();
            let bld_model = if proj.properties.preferred_model.trim().is_empty() {
                Some(format!("{harness_str} default"))
            } else {
                Some(proj.properties.preferred_model.clone())
            };
            let bld_role = if proj.properties.preferred_harness == HarnessKind::Master {
                "builder_master"
            } else {
                "builder"
            };
            let bld_attached_tools = runtime.attached_tools().list_for_entity(&bld_entity_id);
            entities.push(AgentEntityDescriptorDto {
                entity_id: bld_entity_id.clone(),
                display_name: format!("Builder · {}", proj.name),
                category: "builder".to_string(),
                role_id: bld_role.to_string(),
                building_id: bld_entity_id,
                project_id: Some(pid.clone()),
                backing_project_id: None,
                custom_profile_id: None,
                icon_glyph: "BLD".to_string(),
                accent_color: "#818cf8".to_string(),
                description: format!(
                    "Coding builder bay (`{harness_str}`) executing scoped code work for `{pid}`."
                ),
                model_slot: None,
                effective_model: bld_model,
                harness: Some(harness_str),
                privileges: Vec::new(),
                capabilities: vec!["coding".to_string(), "git_edits".to_string(), pid.clone()],
                tools: vec!["stack-contract.md".to_string()],
                attached_tools: bld_attached_tools,
                skills: Vec::new(),
                process_contexts: Vec::new(),
                prompt_ids: vec!["builder_stack_contract".to_string()],
                has_prompt_override: false,
                prompt_pinned_by_operator: false,
                live_status: status_from_stats(bld_stats, true),
                recent_runs: bld_stats.map(|s| s.runs).unwrap_or(0),
                recent_errors: bld_stats.map(|s| s.errors).unwrap_or(0),
                avg_cache_hit_pct: cache_pct_from_stats(bld_stats),
                total_recent_tokens: bld_stats.map(|s| s.total_tokens).unwrap_or(0),
                last_active_at: bld_stats.and_then(|s| s.last_active),
                removable: false,
            });
        }
    }

    // 3. Shared Agent Hall profiles & operator/agent-forged Custom Entities.
    if let Ok(profiles) = runtime.registry().list_all_agent_profiles().await {
        for prof in profiles {
            let entity_id = format!("agent_hall:{}", prof.id);
            let role_id = match prof.agent_kind {
                AgentKind::HumanTrier => "human_trier",
                AgentKind::ArtifactProducer => "artifact_producer",
                AgentKind::Specialist => "specialist",
            };
            let category = if prof.origin == AgentOrigin::Builtin {
                "agent_hall"
            } else {
                "custom"
            };
            let stats = stats_by_building.get(if entity_id == "agent_hall:human-trier" {
                "human_trier"
            } else {
                &entity_id
            });
            let prompt_id = format!("agent_profile:{}", prof.id);
            let has_ov = active_overrides.contains_key(&prompt_id);
            let pinned = active_overrides
                .get(&prompt_id)
                .is_some_and(|o| o.pinned_by_operator);
            let glyph = prof.icon_glyph.clone().unwrap_or_else(|| {
                match prof.agent_kind {
                    AgentKind::HumanTrier => "QA".to_string(),
                    AgentKind::ArtifactProducer => "ART".to_string(),
                    AgentKind::Specialist => "AGT".to_string(),
                }
            });
            let accent = match prof.agent_kind {
                AgentKind::HumanTrier => "#fb923c",
                AgentKind::ArtifactProducer => "#e879f9",
                AgentKind::Specialist => "#14b8a6",
            };
            let privileges = runtime
                .prompt_overrides()
                .resolve_privileges(&entity_id, &prof.privileges);

            let attached_tools = runtime.attached_tools().list_for_entity(&entity_id);
            let mut profile_tools = prof.allowed_tools.clone();
            for at in &attached_tools {
                if at.enabled && !profile_tools.contains(&at.tool_name) {
                    profile_tools.push(at.tool_name.clone());
                }
            }

            entities.push(AgentEntityDescriptorDto {
                entity_id: entity_id.clone(),
                display_name: prof.name.clone(),
                category: category.to_string(),
                role_id: role_id.to_string(),
                building_id: entity_id,
                project_id: if prof.is_global() {
                    None
                } else {
                    Some(prof.project_id.as_str().to_string())
                },
                backing_project_id: prof.backing_project_id.clone(),
                custom_profile_id: Some(prof.id.clone()),
                icon_glyph: glyph,
                accent_color: accent.to_string(),
                description: prof.description.clone(),
                model_slot: None,
                effective_model: prof.model.clone(),
                harness: prof
                    .harness
                    .map(|h| h.as_str().to_string())
                    .or_else(|| Some("harness-core".to_string())),
                privileges,
                capabilities: vec![prof.agent_kind.as_str().to_string(), prof.id.clone()],
                tools: profile_tools,
                attached_tools,
                skills: prof.skills.clone(),
                process_contexts: prof.process_contexts.clone(),
                prompt_ids: vec![prompt_id],
                has_prompt_override: has_ov,
                prompt_pinned_by_operator: pinned,
                live_status: status_from_stats(stats, prof.enabled),
                recent_runs: stats.map(|s| s.runs).unwrap_or(0),
                recent_errors: stats.map(|s| s.errors).unwrap_or(0),
                avg_cache_hit_pct: cache_pct_from_stats(stats),
                total_recent_tokens: stats.map(|s| s.total_tokens).unwrap_or(0),
                last_active_at: stats.and_then(|s| s.last_active),
                removable: prof.origin != AgentOrigin::Builtin,
            });
        }
    }

    // Running spans are held in memory until completion. Keep them separate
    // from recent_runs, which counts the persisted telemetry list.
    for entity in &mut entities {
        if entity.live_status != "disabled"
            && let Some(span) = runtime.find_in_flight_span_for_building(&entity.building_id)
        {
            entity.live_status = "running".into();
            entity.last_active_at = entity.last_active_at.max(Some(span.started_at));
            if span.harness.is_some() {
                entity.harness = span.harness;
            }
        }
    }

    AgentDirectoryDto {
        entities,
        builtin_attachable_tools: crate::attached_tools::builtin_attachable_tools_catalog(),
        generated_at: now,
    }
}

fn status_from_stats(stats: Option<&SpanStats>, enabled: bool) -> String {
    if !enabled {
        return "disabled".to_string();
    }
    let Some(s) = stats else {
        return "idle".to_string();
    };
    if s.running {
        "running".to_string()
    } else if s.errors > 0 && s.errors * 3 >= s.runs.max(1) {
        "error".to_string()
    } else {
        "idle".to_string()
    }
}

fn cache_pct_from_stats(stats: Option<&SpanStats>) -> f64 {
    let Some(s) = stats else {
        return 0.0;
    };
    if s.total_input == 0 {
        return 0.0;
    }
    ((s.total_cached as f64 / s.total_input as f64) * 1000.0).round() / 10.0
}

/// Normalize an entity target alias (`"ops"` -> `"system_ops"`, `"eff"` -> `"efficiency_architect"`,
/// `"pm:foo"` -> `"project_manager:foo"`, etc.).
pub fn resolve_entity_alias<'a>(
    raw: &str,
    directory: &'a AgentDirectoryDto,
) -> Option<&'a AgentEntityDescriptorDto> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "ops" | "lane_ops" | "system-ops" | "system_ops" => "system_ops".to_string(),
        "eff" | "efficiency" | "perf" | "efficiency-architect" | "efficiency_architect" => {
            "efficiency_architect".to_string()
        }
        "quota" | "quota-strategist" | "quota_strategist" => "quota_strategist".to_string(),
        "goals" | "goal-director" | "goal_director" => "goal_director".to_string(),
        "inbox" | "inbox-steward" | "inbox_steward" => "inbox_steward".to_string(),
        "trier" | "human-trier" | "human_trier" => "human_trier".to_string(),
        "cat" | "belt" | "router" | "categorizer" => "categorizer".to_string(),
        _ => {
            if let Some(pid) = lower.strip_prefix("pm:").or_else(|| lower.strip_prefix("project:"))
            {
                format!("project_manager:{}", pid.trim())
            } else {
                lower.clone()
            }
        }
    };

    directory
        .entities
        .iter()
        .find(|e| e.entity_id.eq_ignore_ascii_case(&canonical))
        .or_else(|| {
            directory.entities.iter().find(|e| {
                e.building_id.eq_ignore_ascii_case(trimmed)
                    || e.custom_profile_id
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(trimmed))
            })
        })
}

/// Hybrid capability-to-entity selector used when `target_entity_id` is omitted.
///
/// Tries System One / Decisions API (Gemini Decisions or TypeSafe Jev) when configured on the
/// Categorizer slot or credentials, falling back deterministically to zero-LLM directory scoring.
async fn select_target_by_capability<'a>(
    runtime: &AnvilRuntime,
    directory: &'a AgentDirectoryDto,
    from_entity_id: &str,
    visited: &HashSet<String>,
    query: &str,
    project_id: Option<&str>,
) -> Option<(&'a AgentEntityDescriptorDto, &'static str, String)> {
    let candidates: Vec<&AgentEntityDescriptorDto> = directory
        .entities
        .iter()
        .filter(|e| {
            !e.entity_id.eq_ignore_ascii_case(from_entity_id)
                && !visited.contains(&e.entity_id.to_ascii_lowercase())
                && e.live_status != "disabled"
                && e.category != "builder" // builders are driven by PMs, not directly messaged
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // Path 1: Fast System One / Decisions API routing when configured.
    if let Some(slot_model) = runtime.effective_building_model_name(SLOT_CATEGORIZER)
        && let Some(backend) = anvil_categorizer::parse_decisions_backend(&slot_model)
        && let Some((chosen_id, score_note)) =
            try_decisions_agent_pick(&backend, &candidates, query, project_id).await
        && let Some(ent) = candidates
            .iter()
            .copied()
            .find(|e| e.entity_id.eq_ignore_ascii_case(&chosen_id))
    {
        return Some((ent, "decisions_api", score_note));
    }

    // Path 2: Fast deterministic 0-LLM capability & keyword scoring across the live Directory.
    let q = query.to_ascii_lowercase();
    let mut best: Option<(&AgentEntityDescriptorDto, i32, String)> = None;

    for ent in &candidates {
        let mut score = 0i32;
        let mut hits: Vec<&str> = Vec::new();

        for cap in &ent.capabilities {
            let c = cap.to_ascii_lowercase();
            let norm = c.replace('_', " ");
            if q.contains(&c) || q.contains(&norm) {
                score += 18;
                hits.push(cap.as_str());
            }
        }
        if ent.entity_id == "efficiency_architect"
            && (q.contains("token")
                || q.contains("cache")
                || q.contains("bloat")
                || q.contains("prompt")
                || q.contains("efficien")
                || q.contains("slow")
                || q.contains("self-improv")
                || q.contains("self improv")
                || q.contains("misalign")
                || q.contains("perf")
                || q.contains("error spike")
                || q.contains("glaring"))
        {
            score += 30;
            hits.push("efficiency/prompt/self-improve signal");
        }
        if ent.entity_id == "system_ops"
            && (q.contains("node")
                || q.contains("peer")
                || q.contains("mesh")
                || q.contains("disk")
                || q.contains("browser")
                || q.contains("oauth")
                || q.contains("login")
                || q.contains("daemon")
                || q.contains("error")
                || q.contains("crash")
                || q.contains("schedule"))
        {
            score += 26;
            hits.push("ops/infra/error signal");
        }
        if ent.entity_id == "quota_strategist"
            && (q.contains("quota")
                || q.contains("burn")
                || q.contains("reset")
                || q.contains("model")
                || q.contains("429")
                || q.contains("rate limit"))
        {
            score += 28;
            hits.push("quota/model signal");
        }
        if ent.entity_id == "goal_director"
            && (q.contains("goal") || q.contains("milestone") || q.contains("evergreen"))
        {
            score += 25;
            hits.push("goal signal");
        }
        if ent.entity_id == "human_trier"
            && (q.contains("qa") || q.contains("test ui") || q.contains("visual bug"))
        {
            score += 24;
            hits.push("qa signal");
        }
        if let Some(pid) = project_id
            && ent.entity_id.eq_ignore_ascii_case(&format!("project_manager:{pid}"))
        {
            score += 12;
            hits.push("project_id match");
        }

        if score > 0 && best.as_ref().is_none_or(|(_, bs, _)| score > *bs) {
            let reason = if hits.is_empty() {
                format!("Matched `{}` directory descriptor", ent.entity_id)
            } else {
                format!("Directory matched `{}` via {}", ent.entity_id, hits.join(", "))
            };
            best = Some((*ent, score, reason));
        }
    }

    best.map(|(ent, _, reason)| (ent, "heuristic_directory", reason))
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|e| e.entity_id == "system_ops")
                .or_else(|| candidates.first().copied())
                .map(|ent| {
                    (
                        ent,
                        "heuristic_directory",
                        format!("Defaulted to `{}` for general inter-agent inquiry", ent.entity_id),
                    )
                })
        })
}

/// Optional ultra-fast System One / Decisions API pick across the live candidate directory.
async fn try_decisions_agent_pick(
    backend: &anvil_categorizer::DecisionsBackend,
    candidates: &[&AgentEntityDescriptorDto],
    query: &str,
    project_id: Option<&str>,
) -> Option<(String, String)> {
    use anvil_categorizer::DecisionsBackend;
    // Cap candidate list to top 16 distinct entities to stay ultra-fast.
    let choices: Vec<String> = candidates
        .iter()
        .take(16)
        .map(|e| e.entity_id.clone())
        .collect();
    if choices.len() < 2 {
        return None;
    }
    let directory_summary: String = candidates
        .iter()
        .take(16)
        .map(|e| format!("- `{}` ({}): {}", e.entity_id, e.display_name, e.description))
        .collect::<Vec<_>>()
        .join("\n");
    let context = format!(
        "Anvil Agents Live Directory:\n{directory_summary}\n\nProject context: {}\nInter-agent query: {}",
        project_id.unwrap_or("cluster"),
        query.trim()
    );

    let (url, gemini_key, bearer_key, body) = match backend {
        DecisionsBackend::OpenAiDecisions { model } => {
            let key = anvil_cli_runtime::read_secret_or_env("OPENAI_API_KEY")?;
            let url = anvil_cli_runtime::read_secret_or_env("OPENAI_DECISIONS_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1/decisions".to_string());
            let choice_items: Vec<serde_json::Value> = candidates
                .iter()
                .take(16)
                .map(|e| {
                    json!({
                        "value": e.entity_id,
                        "description": format!("{} — {}", e.display_name, e.description),
                    })
                })
                .collect();
            let body = json!({
                "model": model,
                "input": context,
                "questions": [{
                    "type": "choice",
                    "name": "target_entity",
                    "instructions": "Which single Anvil agent entity is best suited to handle this inter-agent request?",
                    "choices": choice_items
                }]
            });
            (url, None::<String>, Some(key), body)
        }
        DecisionsBackend::GeminiDecisions { model } => {
            let key = anvil_cli_runtime::read_secret_or_env("GEMINI_API_KEY")
                .or_else(|| anvil_cli_runtime::read_secret_or_env("GOOGLE_API_KEY"))?;
            let url = anvil_cli_runtime::read_secret_or_env("GEMINI_DECISIONS_URL")
                .unwrap_or_else(|| {
                    "https://generativelanguage.googleapis.com/v1beta/decisions".to_string()
                });
            let body = json!({
                "model": model,
                "input": context,
                "questions": [{
                    "id": "target_entity",
                    "prompt": "Which single Anvil agent entity is best suited to handle this inter-agent request?",
                    "choice": { "options": choices }
                }]
            });
            (url, Some(key), None::<String>, body)
        }
        DecisionsBackend::TypeSafeJev { model } => {
            let key = anvil_cli_runtime::read_secret_or_env("TYPESAFE_API_KEY")?;
            let url = anvil_cli_runtime::read_secret_or_env("TYPESAFE_SYSTEMONE_URL")
                .unwrap_or_else(|| "https://api.typesafe.ai/v1/systemone".to_string());
            let body = json!({
                "model": model,
                "state": {
                    "directory": directory_summary,
                    "project_id": project_id.unwrap_or("cluster"),
                    "query": query.trim(),
                },
                "questions": [{
                    "id": "target_entity",
                    "prompt": "Which single Anvil agent entity is best suited to handle this inter-agent request?",
                    "type": "choice",
                    "options": choices
                }]
            });
            (url, None::<String>, Some(key), body)
        }
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .ok()?;
    let mut req = client.post(&url).json(&body);
    if let Some(k) = gemini_key {
        req = req.header("x-goog-api-key", k);
    }
    if let Some(k) = bearer_key {
        req = req.bearer_auth(k);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: serde_json::Value = resp.json().await.ok()?;
    // Parse either Gemini Decisions or TypeSafe Jev answer shape cleanly.
    let picked = val
        .get("answers")
        .or_else(|| val.get("results"))
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| {
            first
                .get("choice")
                .and_then(|c| c.get("selected").or_else(|| c.get("value")).or(Some(c)))
                .or_else(|| first.get("value"))
                .or_else(|| first.get("answer"))
                .and_then(|s| s.as_str())
        })?;
    if choices.iter().any(|c| c.eq_ignore_ascii_case(picked)) {
        Some((
            picked.to_string(),
            format!(
                "System One ({}) selected `{picked}` from {} directory entities",
                backend.display_name(),
                choices.len()
            ),
        ))
    } else {
        None
    }
}

/// Returns `true` if routing an inter-agent message to `target` requires `AuthScope::Admin` (`C2`).
///
/// Forbids non-Admin (`AuthScope::Execute`) callers from escalating into `system_ops`,
/// `efficiency_architect`, any `agent_hall:*` / custom Agent Hall entity (`InvokeAgentProfile` is
/// Admin-gated), or any entity holding high-trust privileges.
pub(crate) fn is_privileged_inter_agent_target(target: &AgentEntityDescriptorDto) -> bool {
    let tid = target.entity_id.trim().to_ascii_lowercase();
    if matches!(tid.as_str(), "system_ops" | "efficiency_architect")
        || tid.starts_with("agent_hall:")
        || target.custom_profile_id.is_some()
    {
        return true;
    }
    target.privileges.iter().any(|p| {
        matches!(
            p,
            AgentPrivilege::MutateAgentPrompts
                | AgentPrivilege::DispatchSelfImprovement
                | AgentPrivilege::ForgeCustomEntities
        )
    })
}

fn is_privileged_explicit_target_name(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "system_ops"
            | "system-ops"
            | "ops"
            | "efficiency_architect"
            | "efficiency-architect"
            | "efficiency"
            | "eff"
    ) || lower.starts_with("agent_hall:")
}

/// Route an inter-agent message requested via an external client RPC (`ClientRequest::RouteInterAgentMessage`),
/// enforcing strict non-Admin isolation (`C2`):
/// - Admin callers retain full switchboard access (normalizing empty `from_entity_id` to `"operator"`).
/// - Non-Admin (`AuthScope::Execute`) callers NEVER control `from_entity_id` (derived strictly from
///   authenticated caller identity, never `"operator"` or empty string) and are strictly forbidden
///   from routing—explicitly or via `"auto"` capability resolution—to `system_ops`,
///   `efficiency_architect`, `agent_hall:*`, or any Admin-privileged entity.
pub async fn route_inter_agent_message_for_client(
    runtime: &AnvilRuntime,
    mut req: InterAgentRouteRequestDto,
    caller_is_admin: bool,
    caller_device_id: Option<&str>,
) -> std::result::Result<InterAgentMessageDto, anvil_protocol::WireError> {
    if caller_is_admin {
        if req.from_entity_id.trim().is_empty() {
            req.from_entity_id = "operator".to_string();
        }
        return Ok(route_inter_agent_message_inner(runtime, req, true, true).await);
    }

    // C2: Derive sender identity strictly from authenticated caller — never trust caller-supplied
    // `"operator"`, empty string, or spoofed privileged agent IDs.
    let derived_from = caller_device_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|did| format!("device:{did}"))
        .unwrap_or_else(|| "client:execute".to_string());
    req.from_entity_id = derived_from;

    let directory = build_agent_directory(runtime).await;
    if let Some(ref explicit) = req.target_entity_id
        && !explicit.trim().is_empty()
        && !explicit.trim().eq_ignore_ascii_case("auto")
    {
        if is_privileged_explicit_target_name(explicit) {
            return Err(anvil_protocol::WireError::new(
                anvil_protocol::WireErrorCode::Unauthorized,
                format!(
                    "routing inter-agent messages to privileged target `{}` requires 'admin' scope",
                    explicit.trim()
                ),
            ));
        }
        if let Some(resolved) = resolve_entity_alias(explicit, &directory)
            && is_privileged_inter_agent_target(resolved)
        {
            return Err(anvil_protocol::WireError::new(
                anvil_protocol::WireErrorCode::Unauthorized,
                format!(
                    "routing inter-agent messages to privileged target `{}` requires 'admin' scope",
                    resolved.entity_id
                ),
            ));
        }
    }

    route_inter_agent_message_checked(runtime, req, true, false).await
}

/// Route an inter-agent message through the central Switchboard, enforcing loop/hop-depth
/// protection, privilege verification, and live target execution.
pub async fn route_inter_agent_message(
    runtime: &AnvilRuntime,
    req: InterAgentRouteRequestDto,
) -> InterAgentMessageDto {
    route_inter_agent_message_inner(runtime, req, false, true).await
}

async fn route_inter_agent_message_inner(
    runtime: &AnvilRuntime,
    req: InterAgentRouteRequestDto,
    caller_is_authenticated_human: bool,
    allow_privileged_targets: bool,
) -> InterAgentMessageDto {
    match route_inter_agent_message_checked(
        runtime,
        req.clone(),
        caller_is_authenticated_human,
        allow_privileged_targets,
    )
    .await
    {
        Ok(entry) => entry,
        Err(err) => {
            let now = Utc::now();
            let entry = InterAgentMessageDto {
                msg_id: format!("iam-{}", &Uuid::new_v4().simple().to_string()[..12]),
                from_entity_id: req.from_entity_id.trim().to_string(),
                to_entity_id: req
                    .target_entity_id
                    .unwrap_or_else(|| "auto".to_string()),
                routing_mode: "blocked".to_string(),
                routing_reason: err.message.clone(),
                subject: req.subject,
                payload: req.message,
                project_id: req.project_id,
                response_summary: Some(err.message),
                hop_depth: req.hop_depth,
                status: "blocked_privilege".to_string(),
                metadata: None,
                created_at: now,
                completed_at: Some(Utc::now()),
            };
            record_inter_agent_message(runtime, &entry);
            entry
        }
    }
}

async fn route_inter_agent_message_checked(
    runtime: &AnvilRuntime,
    req: InterAgentRouteRequestDto,
    caller_is_authenticated_human: bool,
    allow_privileged_targets: bool,
) -> std::result::Result<InterAgentMessageDto, anvil_protocol::WireError> {
    let now = Utc::now();
    let msg_id = format!("iam-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let from_id = req.from_entity_id.trim().to_string();
    let from_is_operator =
        allow_privileged_targets && (from_id.eq_ignore_ascii_case("operator") || from_id.is_empty());

    let directory = build_agent_directory(runtime).await;

    // 1. Hop-depth hard cap.
    if req.hop_depth >= MAX_INTER_AGENT_HOPS {
        let entry = InterAgentMessageDto {
            msg_id,
            from_entity_id: from_id,
            to_entity_id: req
                .target_entity_id
                .clone()
                .unwrap_or_else(|| "auto".to_string()),
            routing_mode: "blocked".to_string(),
            routing_reason: format!(
                "Loop guard blocked inter-agent hop_depth={} (max={MAX_INTER_AGENT_HOPS})",
                req.hop_depth
            ),
            subject: req.subject,
            payload: req.message,
            project_id: req.project_id,
            response_summary: Some("Blocked by inter-agent hop depth limit.".to_string()),
            hop_depth: req.hop_depth,
            status: "blocked_loop".to_string(),
            metadata: None,
            created_at: now,
            completed_at: Some(Utc::now()),
        };
        record_inter_agent_message(runtime, &entry);
        return Ok(entry);
    }

    // 2. Privilege check for non-operator senders (authenticated human Execute clients are
    //    authorized for non-privileged targets only and checked explicitly below).
    if !from_is_operator && !caller_is_authenticated_human {
        let sender_has_priv = directory
            .entities
            .iter()
            .find(|e| e.entity_id.eq_ignore_ascii_case(&from_id))
            .is_some_and(|e| e.privileges.contains(&AgentPrivilege::RouteInterAgentComms));
        if !sender_has_priv {
            let entry = InterAgentMessageDto {
                msg_id,
                from_entity_id: from_id.clone(),
                to_entity_id: req
                    .target_entity_id
                    .clone()
                    .unwrap_or_else(|| "auto".to_string()),
                routing_mode: "blocked".to_string(),
                routing_reason: format!(
                    "Sender `{from_id}` lacks `{}` privilege.",
                    AgentPrivilege::RouteInterAgentComms.as_str()
                ),
                subject: req.subject,
                payload: req.message,
                project_id: req.project_id,
                response_summary: Some("Blocked: missing route_inter_agent_comms privilege.".into()),
                hop_depth: req.hop_depth,
                status: "blocked_privilege".to_string(),
                metadata: None,
                created_at: now,
                completed_at: Some(Utc::now()),
            };
            record_inter_agent_message(runtime, &entry);
            return Ok(entry);
        }
    }

    let mut visited: HashSet<String> = req
        .visited_chain
        .iter()
        .map(|v| v.trim().to_ascii_lowercase())
        .collect();
    if !from_id.is_empty() {
        visited.insert(from_id.to_ascii_lowercase());
    }

    // For non-Admin callers, restrict directory visibility strictly to non-privileged entities so
    // `"auto"` capability routing can NEVER resolve to `system_ops`, `efficiency_architect`, or
    // `agent_hall:*`.
    let filtered_directory = if allow_privileged_targets {
        None
    } else {
        Some(AgentDirectoryDto {
            entities: directory
                .entities
                .iter()
                .filter(|e| !is_privileged_inter_agent_target(e))
                .cloned()
                .collect(),
            builtin_attachable_tools: directory.builtin_attachable_tools.clone(),
            generated_at: directory.generated_at,
        })
    };
    let effective_dir = filtered_directory.as_ref().unwrap_or(&directory);

    // 3. Resolve target (direct 0-LLM OR hybrid capability router).
    let (target_entity, routing_mode, routing_reason) =
        if let Some(ref explicit) = req.target_entity_id
            && !explicit.trim().is_empty()
            && !explicit.trim().eq_ignore_ascii_case("auto")
        {
            match resolve_entity_alias(explicit, &directory) {
                Some(ent) => {
                    if !allow_privileged_targets && is_privileged_inter_agent_target(ent) {
                        return Err(anvil_protocol::WireError::new(
                            anvil_protocol::WireErrorCode::Unauthorized,
                            format!(
                                "routing inter-agent messages to privileged target `{}` requires 'admin' scope",
                                ent.entity_id
                            ),
                        ));
                    }
                    (
                        ent,
                        "direct",
                        format!("Direct 0-LLM directory route to `{}`", ent.entity_id),
                    )
                }
                None => {
                    let entry = InterAgentMessageDto {
                        msg_id,
                        from_entity_id: from_id,
                        to_entity_id: explicit.clone(),
                        routing_mode: "direct".to_string(),
                        routing_reason: format!(
                            "Target entity `{explicit}` not found in live Agent Directory."
                        ),
                        subject: req.subject,
                        payload: req.message,
                        project_id: req.project_id,
                        response_summary: Some(format!(
                            "Target entity `{explicit}` does not exist."
                        )),
                        hop_depth: req.hop_depth,
                        status: "failed".to_string(),
                        metadata: None,
                        created_at: now,
                        completed_at: Some(Utc::now()),
                    };
                    record_inter_agent_message(runtime, &entry);
                    return Ok(entry);
                }
            }
        } else {
            let query_text = format!(
                "{} {}",
                req.capability_query.as_deref().unwrap_or(""),
                req.subject
            );
            let full_query = format!("{query_text} {}", req.message);
            // If a non-Admin `"auto"` query specifically targets a privileged entity in the full
            // directory (e.g. "efficiency architect" or "system ops"), reject with Unauthorized
            // instead of silently misrouting or escalating.
            if !allow_privileged_targets
                && let Some((unfiltered_pick, _, _)) = select_target_by_capability(
                    runtime,
                    &directory,
                    &from_id,
                    &visited,
                    &full_query,
                    req.project_id.as_deref(),
                )
                .await
                && is_privileged_inter_agent_target(unfiltered_pick)
            {
                return Err(anvil_protocol::WireError::new(
                    anvil_protocol::WireErrorCode::Unauthorized,
                    format!(
                        "auto-routing to privileged target `{}` requires 'admin' scope",
                        unfiltered_pick.entity_id
                    ),
                ));
            }
            match select_target_by_capability(
                runtime,
                effective_dir,
                &from_id,
                &visited,
                &full_query,
                req.project_id.as_deref(),
            )
            .await
            {
                Some(found) => found,
                None => {
                    let entry = InterAgentMessageDto {
                        msg_id,
                        from_entity_id: from_id,
                        to_entity_id: "none".to_string(),
                        routing_mode: "heuristic_directory".to_string(),
                        routing_reason: "No eligible non-visited target entities available.".into(),
                        subject: req.subject,
                        payload: req.message,
                        project_id: req.project_id,
                        response_summary: Some("No eligible target entity found.".into()),
                        hop_depth: req.hop_depth,
                        status: "failed".to_string(),
                        metadata: None,
                        created_at: now,
                        completed_at: Some(Utc::now()),
                    };
                    record_inter_agent_message(runtime, &entry);
                    return Ok(entry);
                }
            }
        };

    // Defense-in-depth C2 boundary check before delivery.
    if !allow_privileged_targets && is_privileged_inter_agent_target(target_entity) {
        return Err(anvil_protocol::WireError::new(
            anvil_protocol::WireErrorCode::Unauthorized,
            format!(
                "routing inter-agent messages to privileged target `{}` requires 'admin' scope",
                target_entity.entity_id
            ),
        ));
    }

    // 4. Deterministic cycle prevention (`A -> B -> A`).
    if visited.contains(&target_entity.entity_id.to_ascii_lowercase()) {
        let entry = InterAgentMessageDto {
            msg_id,
            from_entity_id: from_id,
            to_entity_id: target_entity.entity_id.clone(),
            routing_mode: routing_mode.to_string(),
            routing_reason: format!(
                "Cycle guard blocked re-entering `{}` (visited: {:?})",
                target_entity.entity_id, req.visited_chain
            ),
            subject: req.subject,
            payload: req.message,
            project_id: req.project_id,
            response_summary: Some("Blocked cycle in inter-agent message chain.".into()),
            hop_depth: req.hop_depth,
            status: "blocked_loop".to_string(),
            metadata: None,
            created_at: now,
            completed_at: Some(Utc::now()),
        };
        record_inter_agent_message(runtime, &entry);
        return Ok(entry);
    }

    let mut next_chain = req.visited_chain.clone();
    if !from_id.is_empty() && !next_chain.iter().any(|v| v.eq_ignore_ascii_case(&from_id)) {
        next_chain.push(from_id.clone());
    }
    next_chain.push(target_entity.entity_id.clone());

    // 5. Execute delivery against the resolved target entity!
    let target_id = target_entity.entity_id.clone();
    let (status, response_summary) = dispatch_to_target_entity(
        runtime,
        target_entity,
        &from_id,
        &req.subject,
        &req.message,
        req.project_id.as_deref(),
        req.hop_depth.saturating_add(1),
        next_chain,
        req.wait_for_reply,
        caller_is_authenticated_human,
    )
    .await;

    let entry = InterAgentMessageDto {
        msg_id,
        from_entity_id: from_id,
        to_entity_id: target_id,
        routing_mode: routing_mode.to_string(),
        routing_reason,
        subject: req.subject,
        payload: req.message,
        project_id: req.project_id,
        response_summary: Some(response_summary),
        hop_depth: req.hop_depth,
        status,
        metadata: None,
        created_at: now,
        completed_at: Some(Utc::now()),
    };
    record_inter_agent_message(runtime, &entry);
    Ok(entry)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_to_target_entity(
    runtime: &AnvilRuntime,
    target: &AgentEntityDescriptorDto,
    from_id: &str,
    subject: &str,
    message: &str,
    project_id: Option<&str>,
    next_hop: u8,
    visited_chain: Vec<String>,
    wait_for_reply: bool,
    caller_is_authenticated_human: bool,
) -> (String, String) {
    let tid = target.entity_id.as_str();
    let directive = format!(
        "[Inter-Agent Switchboard message from `{from_id}` | subject: {subject} | hop={next_hop}]\n{message}"
    );

    if tid == "efficiency_architect" {
        let req = EfficiencyArchitectRequest {
            call_id: format!("eff-iam-{}", &Uuid::new_v4().simple().to_string()[..10]),
            directive,
            project_id: project_id.map(str::to_string),
            error_context: Some(message.to_string()),
            hop_depth: next_hop,
            visited_chain,
        };
        if !wait_for_reply {
            let rt = runtime.clone();
            tokio::spawn(async move {
                let _ = rt.invoke_efficiency_architect(req).await;
            });
            return (
                "delivered".to_string(),
                "Dispatched asynchronously to Efficiency Architect.".to_string(),
            );
        }
        return match runtime.invoke_efficiency_architect(req).await {
            Ok(out) => ("answered".to_string(), out.summary),
            Err(err) => (
                "delivered".to_string(),
                format!("Queued for Efficiency Architect (live model unavailable: {err})"),
            ),
        };
    }

    if tid == "system_ops" {
        if let Some(ops) = runtime.resolve_system_ops_agent() {
            let global_context = runtime.build_live_global_context().await;
            let ops_req = SystemOpsRequest {
                call_id: format!("ops-iam-{}", &Uuid::new_v4().simple().to_string()[..10]),
                burst_id: anvil_messages::BurstId::generate(),
                project_id: project_id.map(str::to_string),
                topic: format!("inter_agent:{from_id}"),
                directive,
                history_tail: Vec::new(),
                global_context,
            };
            if !wait_for_reply {
                tokio::spawn(async move {
                    let _ = ops.handle(ops_req, None).await;
                });
                return (
                    "delivered".to_string(),
                    "Dispatched asynchronously to System Ops.".to_string(),
                );
            }
            return match ops.handle(ops_req, None).await {
                Ok(out) => ("answered".to_string(), out.content),
                Err(err) => ("failed".to_string(), format!("System Ops consult failed: {err}")),
            };
        }
        return (
            "delivered".to_string(),
            "Recorded for System Ops (live LLM offline).".to_string(),
        );
    }

    if tid == "quota_strategist" {
        if let Some(qs) = runtime.resolve_quota_strategist_agent() {
            let global_context = runtime.build_live_global_context().await;
            let qs_req = QuotaStrategistRequest {
                call_id: format!("qs-iam-{}", &Uuid::new_v4().simple().to_string()[..10]),
                burst_id: anvil_messages::BurstId::generate(),
                topic: format!("inter_agent:{from_id}"),
                directive,
                history_tail: Vec::new(),
                global_context,
            };
            if !wait_for_reply {
                tokio::spawn(async move {
                    let _ = qs.handle(qs_req, None).await;
                });
                return (
                    "delivered".to_string(),
                    "Dispatched asynchronously to Quota Strategist.".to_string(),
                );
            }
            return match qs.handle(qs_req, None).await {
                Ok(out) => ("answered".to_string(), out.content),
                Err(err) => (
                    "failed".to_string(),
                    format!("Quota Strategist consult failed: {err}"),
                ),
            };
        }
        return (
            "delivered".to_string(),
            "Recorded for Quota Strategist (live LLM offline).".to_string(),
        );
    }

    if tid == "goal_director" {
        if let Some(gd) = runtime.resolve_goal_director_agent() {
            let global_context = runtime.build_live_global_context().await;
            let gd_req = GoalDirectorRequest {
                call_id: format!("gd-iam-{}", &Uuid::new_v4().simple().to_string()[..10]),
                burst_id: anvil_messages::BurstId::generate(),
                topic: format!("inter_agent:{from_id}"),
                directive,
                history_tail: Vec::new(),
                global_context,
            };
            if !wait_for_reply {
                tokio::spawn(async move {
                    let _ = gd.handle(gd_req, None).await;
                });
                return (
                    "delivered".to_string(),
                    "Dispatched asynchronously to Goal Director.".to_string(),
                );
            }
            return match gd.handle(gd_req, None).await {
                Ok(out) => ("answered".to_string(), out.content),
                Err(err) => (
                    "failed".to_string(),
                    format!("Goal Director consult failed: {err}"),
                ),
            };
        }
        return (
            "delivered".to_string(),
            "Recorded for Goal Director (live LLM offline).".to_string(),
        );
    }

    if let Some(pid_str) = tid.strip_prefix("project_manager:") {
        let pid = ProjectId::new(pid_str);
        // When the operator or an authenticated paired device opens an interactive `Discuss` turn
        // against a Project Manager question card (`wait_for_reply=true`), answer conversationally
        // from live project state without mutating the stack or closing the question card!
        if wait_for_reply
            && (from_id.eq_ignore_ascii_case("operator") || caller_is_authenticated_human)
        {
            let mut ctx = String::new();
            if let Ok(Some(proj)) = runtime.registry().get_project(&pid).await {
                let props = &proj.properties;
                let active_ov = props
                    .active_temporary_override(Utc::now())
                    .map(|ov| {
                        format!(
                            "active temp override: {}/{} until {} (revert_on_pool_reset={:?})",
                            ov.harness,
                            ov.model,
                            ov.expires_at.to_rfc3339(),
                            ov.revert_on_pool_reset
                        )
                    })
                    .unwrap_or_else(|| "none".to_string());
                ctx.push_str(&format!(
                    "Project: `{}` ({})\nSummary: {}\nBuilder: {}/{} | strict_model_lock={} | coding_min_tier={:?} | non_coding_flexible={} | {active_ov}\n",
                    proj.id,
                    proj.name,
                    proj.summary,
                    props.preferred_harness,
                    props.preferred_model,
                    props.strict_model_lock,
                    props.coding_min_tier,
                    props.non_coding_flexible,
                ));
            }
            if let Ok(plinth) = runtime.registry().project_plinth(&pid, 1800, 5).await {
                ctx.push_str("\nLive Stack & Threads:\n");
                ctx.push_str(&plinth.snapshot.render_compact());
                if !plinth.kb_summary.trim().is_empty() {
                    ctx.push_str("\n\nProject KB Summary:\n");
                    ctx.push_str(plinth.kb_summary.trim());
                }
            }
            if let Some(models) = runtime.building_models_registry() {
                let slot = project_manager_slot(pid_str);
                let active_model = models.resolve_model_for_slot(&slot);
                let sys_prompt = format!(
                    "You are the Project Manager for `{pid_str}` answering an operator's interactive \
                     discussion question about an open Question Card BEFORE they submit their final answer. \
                     Be crisp, direct, honest, and grounded strictly in the live project state below. \
                     Explain trade-offs, options, and exact effects clearly in 2-5 concise sentences."
                );
                let user_prompt = format!("{ctx}\n\n## Operator Discussion Question\nSubject: {subject}\n{message}");
                if let Ok(h) = harness::Harness::builder(active_model)
                    .system_prompt(sys_prompt)
                    .max_turns(1)
                    .build()
                {
                    match h.run(user_prompt).await {
                        Ok(out) if !out.final_message.content.trim().is_empty() => {
                            return (
                                "answered".to_string(),
                                out.final_message.content.trim().to_string(),
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            return (
                                "failed".to_string(),
                                format!("Project Manager discussion reply failed: {err}"),
                            );
                        }
                    }
                }
            }
            return (
                "answered".to_string(),
                format!(
                    "Live LLM offline — here is the current state of `{pid_str}`:\n{}",
                    ctx.trim()
                ),
            );
        }
        let signal_id = format!("sig-iam-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let packet = ProjectSignalPacket::new(
            signal_id.clone(),
            pid.clone(),
            ProjectSignalSourceKind::Agent,
            format!("router:{from_id}"),
            format!("Inter-Agent ({from_id})"),
            format!("inter_agent_router:{subject}"),
            format!("Subject: {subject}\n\n{message}"),
        );
        runtime.dock_project_signal(packet);
        return (
            "delivered".to_string(),
            format!(
                "Docked signal `{signal_id}` at Project Manager `{pid_str}` and woke PM floor."
            ),
        );
    }

    if let Some(profile_id) = target.custom_profile_id.as_deref() {
        let reg = runtime.registry();
        let explicit_pid = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new);

        let (wake_proj, profile) = if let Some(pid) = explicit_pid {
            let proj = match reg.get_project(&pid).await {
                Ok(Some(p)) => p,
                Ok(None) => {
                    return (
                        "failed".to_string(),
                        format!(
                            "Target project `{}` is not registered in Anvil.",
                            pid.as_str()
                        ),
                    );
                }
                Err(err) => {
                    return (
                        "failed".to_string(),
                        format!("Failed looking up target project `{}`: {err}", pid.as_str()),
                    );
                }
            };
            let prof = match reg.get_agent_profile(&proj.id, profile_id).await {
                Ok(Some(p)) => p,
                Ok(None) => {
                    return (
                        "failed".to_string(),
                        format!(
                            "Agent Hall profile `{profile_id}` not found or not applicable to project `{}`.",
                            proj.id.as_str()
                        ),
                    );
                }
                Err(err) => {
                    return (
                        "failed".to_string(),
                        format!("Failed looking up Agent Hall profile `{profile_id}`: {err}"),
                    );
                }
            };
            (proj, prof)
        } else {
            let prof = match reg.get_global_agent_profile_raw(profile_id).await {
                Ok(Some(p)) => p,
                Ok(None) => match reg.list_all_agent_profiles().await {
                    Ok(all) => match all.into_iter().find(|p| p.id == profile_id) {
                        Some(p) => p,
                        None => {
                            return (
                                "failed".to_string(),
                                format!("Agent Hall profile `{profile_id}` not found."),
                            );
                        }
                    },
                    Err(err) => {
                        return (
                            "failed".to_string(),
                            format!("Failed looking up Agent Hall profile `{profile_id}`: {err}"),
                        );
                    }
                },
                Err(err) => {
                    return (
                        "failed".to_string(),
                        format!("Failed looking up Agent Hall profile `{profile_id}`: {err}"),
                    );
                }
            };
            let mut candidate_pids: Vec<String> = Vec::new();
            if let Some(bp) = target
                .backing_project_id
                .as_deref()
                .or(prof.backing_project_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                candidate_pids.push(bp.to_string());
            }
            if prof.bound_projects.len() == 1 {
                let bp = prof.bound_projects[0].trim();
                if !bp.is_empty() && !candidate_pids.iter().any(|c| c.eq_ignore_ascii_case(bp)) {
                    candidate_pids.push(bp.to_string());
                }
            }
            if !prof.is_global() {
                let lp = prof.project_id.as_str().trim();
                if !lp.is_empty() && !candidate_pids.iter().any(|c| c.eq_ignore_ascii_case(lp)) {
                    candidate_pids.push(lp.to_string());
                }
            }
            let mut resolved_proj = None;
            for cand in candidate_pids {
                match reg.get_project(&ProjectId::new(cand)).await {
                    Ok(Some(p)) if prof.applies_to_project(p.id.as_str()) => {
                        resolved_proj = Some(p);
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        return (
                            "failed".to_string(),
                            format!("Failed resolving target project for `{profile_id}`: {err}"),
                        );
                    }
                }
            }
            let Some(proj) = resolved_proj else {
                return (
                    "failed".to_string(),
                    format!(
                        "Cannot wake Agent Hall entity `{profile_id}` without a registered target `project_id`."
                    ),
                );
            };
            (proj, prof)
        };

        if !profile.enabled {
            return (
                "failed".to_string(),
                format!("Agent Hall profile `{}` is currently disabled.", profile.id),
            );
        }
        if wake_proj.properties.is_agent_disabled(&profile.id) {
            return (
                "failed".to_string(),
                format!(
                    "Agent Hall profile `{}` is disabled for project `{}`.",
                    profile.id,
                    wake_proj.id.as_str()
                ),
            );
        }

        return match runtime.wake_agent_profile(
            wake_proj.id.clone(),
            profile.id.clone(),
            format!("inter_agent:{from_id}:{subject}"),
            Some(directive),
        ) {
            Ok(()) => (
                "delivered".to_string(),
                format!(
                    "Woke Agent Hall entity `{}` on project `{}`.",
                    profile.id,
                    wake_proj.id.as_str()
                ),
            ),
            Err(err) => ("failed".to_string(), err),
        };
    }

    (
        "delivered".to_string(),
        format!("Logged inter-agent message for `{tid}`."),
    )
}

pub fn record_inter_agent_message(runtime: &AnvilRuntime, msg: &InterAgentMessageDto) {
    let _g = comms_lock().lock().unwrap_or_else(|e| e.into_inner());
    let msg_owned = msg.clone();
    if let Err(err) = runtime
        .store()
        .update_meta_json_tx::<Vec<InterAgentMessageDto>, _, _>(
            META_INTER_AGENT_COMMS_JSON,
            |list| {
                list.insert(0, msg_owned);
                list.truncate(MAX_RETAINED_COMMS);
                Ok((true, ()))
            },
        )
    {
        tracing::warn!(error = %err, "failed persisting inter-agent communication record");
    }
}

pub fn list_inter_agent_messages(
    runtime: &AnvilRuntime,
    entity_id: Option<&str>,
    limit: usize,
) -> Vec<InterAgentMessageDto> {
    let _g = comms_lock().lock().unwrap_or_else(|e| e.into_inner());
    let list = load_inter_agent_messages_locked(runtime);
    let max_n = limit.clamp(1, MAX_RETAINED_COMMS);
    match entity_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(filter) => list
            .into_iter()
            .filter(|m| {
                m.from_entity_id.eq_ignore_ascii_case(filter)
                    || m.to_entity_id.eq_ignore_ascii_case(filter)
            })
            .take(max_n)
            .collect(),
        None => list.into_iter().take(max_n).collect(),
    }
}

fn load_inter_agent_messages_locked(runtime: &AnvilRuntime) -> Vec<InterAgentMessageDto> {
    runtime
        .store()
        .get_meta(META_INTER_AGENT_COMMS_JSON)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<InterAgentMessageDto>>(&raw).ok())
        .unwrap_or_default()
}

/// Forge a brand-new reusable custom agent entity (`AgentProfile`) from the Game Menu, Chat, or a
/// privileged agent. Enforces anti-escalation so autonomous agents cannot self-grant
/// `MutateAgentPrompts` or `DispatchSelfImprovement`.
pub async fn create_custom_entity(
    runtime: &AnvilRuntime,
    actor: SettingActor,
    req: CreateCustomEntityRequestDto,
) -> Result<(AgentEntityDescriptorDto, Vec<String>), String> {
    let name = req.name.trim();
    if name.len() < 2 {
        return Err("Custom entity `name` must be at least 2 characters.".to_string());
    }
    let instructions = req.job_instructions.trim();
    if instructions.len() < 20 {
        return Err("Custom entity `job_instructions` must be at least 20 characters.".to_string());
    }

    let is_op = actor.is_operator();
    if !is_op {
        let actor_id = match &actor {
            SettingActor::Agent { factory_id, .. } => factory_id.as_str(),
            _ => "",
        };
        if !runtime.prompt_overrides().has_privilege(
            actor_id,
            &[],
            AgentPrivilege::ForgeCustomEntities,
        ) {
            return Err(format!(
                "PRIVILEGE DENIED: `{actor_id}` lacks `{}` privilege to forge new entities.",
                AgentPrivilege::ForgeCustomEntities.as_str()
            ));
        }
    }

    let raw_id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let slug = anvil_projects::validate_and_sanitize_profile_id(raw_id)?;

    // C-1: Prevent non-operator actors from overwriting protected `[BUILTIN]` / `[OPERATOR]`
    // profiles or another project's global profile via `create_custom_entity`.
    let existing_global = runtime
        .registry()
        .get_global_agent_profile_raw(&slug)
        .await
        .map_err(|e| format!("failed checking existing agent profile `{slug}`: {e}"))?;
    let actor_project = match &actor {
        SettingActor::Agent { factory_id, .. } => {
            factory_id.strip_prefix("project_manager:").map(str::trim)
        }
        _ => None,
    };
    if !is_op
        && let Some(ref existing) = existing_global
    {
        if existing.is_protected_from_pm() {
            return Err(format!(
                "PROTECTED PROFILE: non-operator actor cannot overwrite `{}` profile `{}`.",
                existing.origin.as_str(),
                existing.id
            ));
        }
        let owned_by_caller = match actor_project {
            Some(caller_pid) if !caller_pid.is_empty() => {
                let creator_conflict = existing
                    .created_by_project
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|c| !c.is_empty() && !c.eq_ignore_ascii_case(caller_pid));
                let bound_conflict = existing
                    .bound_projects
                    .iter()
                    .any(|p| !p.trim().eq_ignore_ascii_case(caller_pid));
                let bound_here = existing.bound_projects.len() == 1
                    && existing.bound_projects[0]
                        .trim()
                        .eq_ignore_ascii_case(caller_pid);
                let created_here = existing
                    .created_by_project
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|c| c.eq_ignore_ascii_case(caller_pid));
                !creator_conflict && !bound_conflict && (bound_here || created_here)
            }
            _ => existing.created_by_project.is_none() && existing.bound_projects.is_empty(),
        };
        if !owned_by_caller {
            return Err(format!(
                "OWNERSHIP DENIED: non-operator actor cannot overwrite existing profile `{}` owned by another project.",
                existing.id
            ));
        }
    }

    let kind = match req
        .agent_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => AgentKind::parse_loose(raw).ok_or_else(|| {
            format!(
                "unsupported agent_kind `{raw}` (expected specialist|human_trier|artifact_producer)"
            )
        })?,
        None => AgentKind::Specialist,
    };

    let harness = match req
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) if raw.eq_ignore_ascii_case("native") || raw.eq_ignore_ascii_case("default") => {
            None
        }
        Some(raw) => Some(HarnessKind::parse_loose(raw).ok_or_else(|| {
            format!("unsupported harness `{raw}` (expected native|codex|claude|agy|pi|master)")
        })?),
        None => None,
    };

    let mut warnings = Vec::new();
    let mut granted_privs: Vec<AgentPrivilege> = Vec::new();
    for p in req.privileges {
        if !is_op
            && matches!(
                p,
                AgentPrivilege::MutateAgentPrompts
                    | AgentPrivilege::DispatchSelfImprovement
                    | AgentPrivilege::ForgeCustomEntities
            )
        {
            warnings.push(format!(
                "Stripped high-trust privilege `{}` from agent-created entity (operator must grant explicitly).",
                p.as_str()
            ));
            continue;
        }
        if !granted_privs.contains(&p) {
            granted_privs.push(p);
        }
    }
    // Always allow inter-agent comms on forged entities when requested or by default.
    if granted_privs.is_empty() {
        granted_privs.push(AgentPrivilege::RouteInterAgentComms);
    }

    let mut profile = AgentProfile::new_global(
        slug.clone(),
        name.to_string(),
        req.description.trim().to_string(),
        instructions.to_string(),
    )
    .with_privileges(granted_privs.iter().map(|p| p.as_str()))
    .with_icon_glyph(req.icon_glyph.as_deref().unwrap_or("CST"));
    profile.agent_kind = kind;
    profile.origin = if is_op {
        AgentOrigin::Operator
    } else {
        AgentOrigin::ProjectManager
    };
    if !is_op {
        profile.created_by_project = actor_project
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
    profile.backing_project_id = req
        .backing_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    profile.bound_projects = req
        .bound_projects
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    profile.harness = harness;
    profile.model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    profile.skills = req.skills;
    profile.process_contexts = req.process_contexts;
    profile.allowed_tools = req.allowed_tools;
    profile.target_url = req.target_url;
    profile.launch_hint = req.launch_hint;
    profile.validate().map_err(|e| e.to_string())?;

    let saved = runtime
        .registry()
        .upsert_agent_profile(profile)
        .await
        .map_err(|e| format!("failed persisting custom entity `{slug}`: {e}"))?;

    let autonomy = AutonomyEngine::new(Arc::clone(runtime.store()));
    let forge_ev = ChangeEvidence {
        rationale: format!("Forged custom entity `{}` ({})", saved.name, saved.id),
        telemetry_evidence: None,
        proof_id: None,
        approval_grant_id: None,
    };
    let _ = autonomy.record_change(
        SettingAddress::new(
            "entity.custom_forge",
            SettingScope::AgentProfile {
                profile_id: saved.id.clone(),
            },
        ),
        actor,
        if is_op {
            AutonomyTier::Tier0Free
        } else {
            AutonomyTier::Tier1Bounded
        },
        json!(null),
        json!({
            "entity_id": format!("agent_hall:{}", saved.id),
            "name": saved.name,
            "kind": saved.agent_kind.as_str(),
            "backing_project_id": saved.backing_project_id,
            "privileges": saved.privileges,
        }),
        format!("Forged custom entity `{}` ({})", saved.name, saved.id),
        &forge_ev,
        Utc::now(),
    );

    let dir = build_agent_directory(runtime).await;
    let entity_id = format!("agent_hall:{}", saved.id);
    let descriptor = dir
        .entities
        .into_iter()
        .find(|e| e.entity_id == entity_id)
        .ok_or_else(|| format!("Forged entity `{entity_id}` missing from directory"))?;
    Ok((descriptor, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AnvilRuntimeConfig, AnvilRuntimeOverrides};

    async fn test_runtime() -> AnvilRuntime {
        let cfg = AnvilRuntimeConfig {
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        };
        AnvilRuntime::start_with_overrides(cfg, AnvilRuntimeOverrides::default())
            .await
            .expect("start test runtime")
    }

    #[tokio::test]
    async fn human_trier_directory_tracks_live_hall_and_per_building_failures() {
        let rt = test_runtime().await;
        let update = |status: &str| anvil_categorizer::CategorizerEvent::SpecialistAgentUpdated {
            call_id: Some("qa".into()),
            requested_model: None,
            project_id: "demo".into(),
            profile_id: "human-trier".into(),
            profile_name: "Human Trier".into(),
            trigger: "human_trier:pm_qa_dispatch".into(),
            access: "read_only".into(),
            status: status.into(),
            target_harness: Some("agy".into()),
            skills: vec![],
            summary: status.into(),
            findings: vec![],
            model: None,
            input_tokens: 0,
            output_tokens: 0,
        };
        rt.record_categorizer_span(&update("running"));
        let live = build_agent_directory(&rt).await;
        for id in ["human_trier", "agent_hall:human-trier"] {
            let row = live.entities.iter().find(|e| e.entity_id == id).unwrap();
            assert_eq!(row.live_status, "running");
            assert_eq!(row.harness.as_deref(), Some("agy"));
            assert!(row.last_active_at.is_some());
        }
        rt.record_categorizer_span(&update("failed"));
        let mut span = rt
            .store()
            .list_execution_spans_for_building("agent_hall", 1)
            .unwrap()
            .pop()
            .unwrap();
        span.building_id = "human_trier".into();
        span.span_id = "resp-qa".into();
        rt.store().upsert_execution_span(&span).unwrap();
        for id in ["human_trier", "agent_hall:human-trier"] {
            let debug = rt.inspect_building_execution(id, 25).await.unwrap();
            assert_eq!(debug.recent_spans.len(), 1, "paired calls must count once");
            assert_eq!(debug.recent_spans[0].span_id, "resp-qa");
        }
        for n in 0..26 {
            span.span_id = format!("qa-{n}");
            span.started_at = Utc::now() - chrono::Duration::days(9) + chrono::Duration::seconds(n);
            span.status = if n < 6 { "failed" } else { "completed" }.into();
            rt.store().upsert_execution_span(&span).unwrap();
        }
        let dir = build_agent_directory(&rt).await;
        for (id, runs, errors) in [("human_trier", 25, 5), ("agent_hall:human-trier", 25, 5)] {
            let row = dir.entities.iter().find(|e| e.entity_id == id).unwrap();
            let debug = rt.inspect_building_execution(id, 25).await.unwrap();
            assert_ne!(row.live_status, "running");
            assert_eq!((row.recent_runs, row.recent_errors), (runs, errors));
            assert_eq!(debug.recent_spans.len(), runs);
            assert_eq!(
                debug
                    .recent_spans
                    .iter()
                    .filter(|s| s.status == "failed")
                    .count(),
                errors
            );
        }
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn linked_qa_activation_is_durable_and_matches_context() {
        use anvil_projects::{NewWorkItem, Project, ProjectId, WorkItemStatus};
        let rt = test_runtime().await;
        let pid = ProjectId::new("demo");
        let reg = rt.registry();
        reg.register_project(Project::new(pid.clone(), "Demo"))
            .await
            .unwrap();
        let work = reg
            .enqueue(
                &pid,
                NewWorkItem::human_trier_review("QA", "Verify drawers"),
            )
            .await
            .unwrap();
        reg.sync_work_status(
            &pid,
            &work.id,
            WorkItemStatus::Active,
            Some("dispatched to human_trier `human-trier`".into()),
        )
        .await
        .unwrap();
        rt.flush_project_events().await;
        let events = rt.store().all_events_after(0, 100).unwrap();
        assert!(events.iter().any(|e| matches!(&e.event,
            anvil_protocol::DaemonEvent::WorkItemChanged {
                status, work_item_id, prompt: Some(_), work_item_json: Some(item), ..
            } if status == "active" && work_item_id == work.id.as_str() && item["status"] == "active"
        )));
        let context = serde_json::to_value(reg.global_context().await.unwrap()).unwrap();
        let stack = &context["projects"][0]["stack"];
        assert_eq!(stack["active"]["status"], "active");
        assert_eq!(stack["active_items"][0]["id"], work.id.as_str());
        assert_eq!(stack["queued"], serde_json::json!([]));
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn directory_exposes_efficiency_architect_and_hybrid_router_enforces_guards() {
        let rt = test_runtime().await;
        let dir = build_agent_directory(&rt).await;

        let eff = dir
            .entities
            .iter()
            .find(|e| e.entity_id == "efficiency_architect")
            .expect("efficiency_architect present in live directory");
        assert_eq!(eff.backing_project_id.as_deref(), Some("anvil-agents"));
        assert!(eff.privileges.contains(&AgentPrivilege::MutateAgentPrompts));
        assert!(eff.privileges.contains(&AgentPrivilege::DispatchSelfImprovement));
        assert!(eff.privileges.contains(&AgentPrivilege::RouteInterAgentComms));
        assert!(eff.privileges.contains(&AgentPrivilege::ForgeCustomEntities));

        // Alias resolution works cleanly with zero LLM calls.
        assert_eq!(
            resolve_entity_alias("eff", &dir).map(|e| e.entity_id.as_str()),
            Some("efficiency_architect")
        );
        assert_eq!(
            resolve_entity_alias("ops", &dir).map(|e| e.entity_id.as_str()),
            Some("system_ops")
        );

        // Capability auto-routing picks efficiency_architect on token/prompt efficiency inquiries.
        let routed = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: None,
                capability_query: Some("diagnose token cache bloat and prompt misalignment".into()),
                subject: "Cache hit regression".into(),
                message: "Cache hit dropped to 12% and prompt context is bloated.".into(),
                project_id: None,
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(routed.to_entity_id, "efficiency_architect");
        assert_eq!(routed.routing_mode, "heuristic_directory");
        assert_eq!(routed.status, "delivered");

        // Hop-depth cap blocks runaway loops cleanly.
        let blocked_hop = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "system_ops".into(),
                target_entity_id: Some("efficiency_architect".into()),
                capability_query: None,
                subject: "Loop test".into(),
                message: "Should be blocked by hop cap".into(),
                project_id: None,
                hop_depth: MAX_INTER_AGENT_HOPS,
                visited_chain: vec!["a".into(), "b".into(), "c".into()],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(blocked_hop.status, "blocked_loop");

        // Cycle detection blocks A -> B -> A.
        let blocked_cycle = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "efficiency_architect".into(),
                target_entity_id: Some("system_ops".into()),
                capability_query: None,
                subject: "Cycle test".into(),
                message: "Should block returning to system_ops".into(),
                project_id: None,
                hop_depth: 1,
                visited_chain: vec!["system_ops".into()],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(blocked_cycle.status, "blocked_loop");

        // Comms log persists and filters by entity_id.
        let eff_comms = list_inter_agent_messages(&rt, Some("efficiency_architect"), 20);
        assert!(eff_comms.len() >= 3);
    }

    #[tokio::test]
    async fn custom_entity_forge_enforces_anti_escalation_and_updates_directory() {
        let rt = test_runtime().await;

        // 1. Agent-forged entity has high-trust privileges stripped automatically.
        let (agent_forged, warnings) = create_custom_entity(
            &rt,
            SettingActor::agent("efficiency_architect", "efficiency_architect"),
            CreateCustomEntityRequestDto {
                id: None,
                name: "Latency Sentinel".into(),
                description: "Watches builder turnaround times and flags stalls.".into(),
                agent_kind: Some("specialist".into()),
                job_instructions: "Audit recent builder spans and flag latency anomalies cleanly."
                    .into(),
                icon_glyph: Some("LAT".into()),
                backing_project_id: Some("anvil-agents".into()),
                bound_projects: vec![],
                harness: None,
                model: Some("openai-codex/gpt-6.3-astra".into()),
                skills: vec![],
                process_contexts: vec![],
                allowed_tools: vec![],
                privileges: vec![
                    AgentPrivilege::MutateAgentPrompts,
                    AgentPrivilege::DispatchSelfImprovement,
                    AgentPrivilege::RouteInterAgentComms,
                ],
                target_url: None,
                launch_hint: None,
            },
        )
        .await
        .expect("efficiency_architect has ForgeCustomEntities privilege");
        assert_eq!(agent_forged.entity_id, "agent_hall:latency-sentinel");
        assert_eq!(agent_forged.icon_glyph, "LAT");
        assert!(!agent_forged.privileges.contains(&AgentPrivilege::MutateAgentPrompts));
        assert!(!agent_forged.privileges.contains(&AgentPrivilege::DispatchSelfImprovement));
        assert!(agent_forged.privileges.contains(&AgentPrivilege::RouteInterAgentComms));
        assert_eq!(warnings.len(), 2);

        // 2. Operator CAN grant high-trust privileges directly when forging an entity.
        let (op_forged, op_warnings) = create_custom_entity(
            &rt,
            SettingActor::operator("operator", "studio"),
            CreateCustomEntityRequestDto {
                id: Some("prompt-auditor".into()),
                name: "Prompt Auditor".into(),
                description: "Operator-authorized prompt tuner.".into(),
                agent_kind: Some("specialist".into()),
                job_instructions: "Review misaligned system prompts and tune wording carefully."
                    .into(),
                icon_glyph: Some("AUD".into()),
                backing_project_id: Some("anvil-agents".into()),
                bound_projects: vec![],
                harness: None,
                model: None,
                skills: vec![],
                process_contexts: vec![],
                allowed_tools: vec![],
                privileges: vec![
                    AgentPrivilege::MutateAgentPrompts,
                    AgentPrivilege::RouteInterAgentComms,
                ],
                target_url: None,
                launch_hint: None,
            },
        )
        .await
        .expect("operator forge succeeds");
        assert!(op_warnings.is_empty());
        assert!(op_forged.privileges.contains(&AgentPrivilege::MutateAgentPrompts));
    }

    #[tokio::test]
    async fn wi101_c1_h5_l1_custom_entity_protection_validation_and_delivery_hardening() {
        let rt = test_runtime().await;
        let reg = rt.registry();

        // Seed builtins (`human-trier`, `videographer`), an operator profile bound strictly to
        // `proj-b`, and a PM-origin profile owned by `proj-b`.
        reg.ensure_builtin_agent_profiles().await.unwrap();
        let op_bound = AgentProfile::new_global(
            "op-secret",
            "Op Secret",
            "Operator profile bound to proj-b",
            "Audit proj-b strictly.",
        )
        .with_origin(AgentOrigin::Operator, None)
        .with_bound_projects(["proj-b"]);
        reg.upsert_agent_profile(op_bound).await.unwrap();

        let pm_other = AgentProfile::new_global(
            "proj-b-scout",
            "Proj B Scout",
            "PM-authored profile owned by proj-b",
            "Watch proj-b stack.",
        )
        .with_origin(AgentOrigin::ProjectManager, Some("proj-b".into()))
        .with_bound_projects(["proj-b"]);
        reg.upsert_agent_profile(pm_other).await.unwrap();

        let base_req = |id: Option<&str>, name: &str| CreateCustomEntityRequestDto {
            id: id.map(str::to_string),
            name: name.into(),
            description: "Custom test entity".into(),
            agent_kind: Some("specialist".into()),
            job_instructions: "Perform thorough read-only audits across target repos cleanly."
                .into(),
            icon_glyph: Some("TST".into()),
            backing_project_id: None,
            bound_projects: vec![],
            harness: None,
            model: None,
            skills: vec![],
            process_contexts: vec![],
            allowed_tools: vec![],
            privileges: vec![AgentPrivilege::RouteInterAgentComms],
            target_url: None,
            launch_hint: None,
        };
        let eff_actor = SettingActor::agent("efficiency_architect", "efficiency_architect");

        // C-1: Non-operator cannot overwrite `[BUILTIN]` (`human-trier` or sanitization variant `"Human Trier"`).
        let err_builtin = create_custom_entity(&rt, eff_actor.clone(), base_req(Some("Human Trier"), "Hijack Trier"))
            .await
            .unwrap_err();
        assert!(err_builtin.contains("PROTECTED PROFILE"), "got: {err_builtin}");

        // C-1: Non-operator cannot overwrite `[OPERATOR]` profile bound to another project.
        let err_op = create_custom_entity(&rt, eff_actor.clone(), base_req(Some("op-secret"), "Hijack Op"))
            .await
            .unwrap_err();
        assert!(err_op.contains("PROTECTED PROFILE"), "got: {err_op}");

        // C-1: Non-operator cannot overwrite another project's PM profile.
        let err_other_pm = create_custom_entity(
            &rt,
            eff_actor.clone(),
            base_req(Some("proj-b-scout"), "Hijack Proj B"),
        )
        .await
        .unwrap_err();
        assert!(err_other_pm.contains("OWNERSHIP DENIED"), "got: {err_other_pm}");

        // H-5: Reject invalid ID (`"!!!"`), invalid `agent_kind`, invalid `harness`, invalid `allowed_tools`.
        let err_bad_id = create_custom_entity(&rt, eff_actor.clone(), base_req(Some("!!!"), "Valid Name"))
            .await
            .unwrap_err();
        assert!(err_bad_id.contains("invalid agent profile_id"), "got: {err_bad_id}");

        let mut bad_kind_req = base_req(Some("bad-kind"), "Bad Kind");
        bad_kind_req.agent_kind = Some("rogue_mode".into());
        assert!(
            create_custom_entity(&rt, eff_actor.clone(), bad_kind_req)
                .await
                .unwrap_err()
                .contains("unsupported agent_kind")
        );

        let mut bad_harness_req = base_req(Some("bad-harness"), "Bad Harness");
        bad_harness_req.harness = Some("nonexistent-cli".into());
        assert!(
            create_custom_entity(&rt, eff_actor.clone(), bad_harness_req)
                .await
                .unwrap_err()
                .contains("unsupported harness")
        );

        let mut bad_tools_req = base_req(Some("bad-tools"), "Bad Tools");
        bad_tools_req.allowed_tools = vec!["read_file".into(), "rm_rf".into()];
        assert!(
            create_custom_entity(&rt, eff_actor.clone(), bad_tools_req)
                .await
                .unwrap_err()
                .contains("unsupported specialist tool")
        );

        // L-1: `deliver_to_entity` validates profile enabled state & registered target project
        // (no hardcoded `"anvil-agents"` fallback) and surfaces wake channel send errors.
        let mut custom_prof = AgentProfile::new_global(
            "custom-watcher",
            "Custom Watcher",
            "Watches target project",
            "Inspect target project read-only.",
        );
        custom_prof.enabled = false;
        reg.upsert_agent_profile(custom_prof.clone()).await.unwrap();

        let target_proj = ProjectId::new("real-proj");
        reg.register_project(anvil_projects::Project::new(
            target_proj.clone(),
            "Real Project",
        ))
        .await
        .unwrap();

        // Disabled custom profile -> status == "failed".
        let disabled_res = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: Some("agent_hall:custom-watcher".into()),
                capability_query: None,
                subject: "Ping".into(),
                message: "Wake disabled profile".into(),
                project_id: Some("real-proj".into()),
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(disabled_res.status, "failed");
        assert!(
            disabled_res
                .response_summary
                .as_deref()
                .is_some_and(|s| s.contains("disabled")),
            "got: {:?}",
            disabled_res.response_summary
        );

        // Enable profile, but omit `project_id` with no registered backing/bound project -> MUST NOT
        // silently fall back to `"anvil-agents"`.
        custom_prof.enabled = true;
        reg.upsert_agent_profile(custom_prof.clone()).await.unwrap();

        let missing_proj_res = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: Some("agent_hall:custom-watcher".into()),
                capability_query: None,
                subject: "Ping".into(),
                message: "No project supplied".into(),
                project_id: None,
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(missing_proj_res.status, "failed");
        assert!(
            missing_proj_res
                .response_summary
                .as_deref()
                .is_some_and(|s| !s.contains("anvil-agents")),
            "must not fall back to hardcoded anvil-agents, got: {:?}",
            missing_proj_res.response_summary
        );

        // Unknown explicit project_id -> status == "failed".
        let unknown_proj_res = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: Some("agent_hall:custom-watcher".into()),
                capability_query: None,
                subject: "Ping".into(),
                message: "Unknown project".into(),
                project_id: Some("ghost-proj".into()),
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(unknown_proj_res.status, "failed");

        // With `enable_live_llm: false` (no wake runner attached), `agent_wake_tx().send()` fails
        // and L-1 MUST surface `status == "failed"` instead of silently reporting `"delivered"`!
        let closed_wake_res = route_inter_agent_message(
            &rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: Some("agent_hall:custom-watcher".into()),
                capability_query: None,
                subject: "Ping".into(),
                message: "Valid project with closed wake receiver".into(),
                project_id: Some("real-proj".into()),
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(closed_wake_res.status, "failed");
        assert!(
            closed_wake_res
                .response_summary
                .as_deref()
                .is_some_and(|s| s.contains("failed enqueuing wake")),
            "L-1: expected send error surfaced, got: {:?}",
            closed_wake_res.response_summary
        );
        // Direct `wake_agent_profile` on a closed wake receiver surfaces Err cleanly.
        let send_err = rt.wake_agent_profile(
            target_proj.clone(),
            "custom-watcher".into(),
            "closed_channel".into(),
            Some("hello".into()),
        );
        assert!(
            send_err.is_err(),
            "L-1: wake_agent_profile must surface agent_wake_tx().send() failure"
        );
        rt.shutdown().await;

        // With an active project organizer listening on `agent_wake_rx`, delivery to a registered
        // project + enabled profile succeeds with `"delivered"`.
        #[derive(Clone)]
        struct OkStubModel;
        #[async_trait::async_trait]
        impl harness::Model for OkStubModel {
            fn name(&self) -> &str {
                "ok-stub"
            }
            async fn complete(
                &self,
                _req: harness::types::ModelRequest,
                _ctx: &harness::RunContext,
            ) -> harness::Result<harness::types::ModelResponse> {
                Ok(harness::types::ModelResponse::text("ok"))
            }
        }
        let live_rt = AnvilRuntime::start_with_overrides(
            AnvilRuntimeConfig {
                enable_live_llm: false,
                ..AnvilRuntimeConfig::default()
            },
            AnvilRuntimeOverrides {
                organizer: Some(Arc::new(
                    anvil_project_manager::HarnessProjectOrganizer::new(OkStubModel),
                )),
                ..AnvilRuntimeOverrides::default()
            },
        )
        .await
        .expect("start live-wake test runtime");
        live_rt
            .registry()
            .register_project(anvil_projects::Project::new(
                target_proj.clone(),
                "Real Project",
            ))
            .await
            .unwrap();
        live_rt
            .registry()
            .upsert_agent_profile(custom_prof)
            .await
            .unwrap();

        let ok_res = route_inter_agent_message(
            &live_rt,
            InterAgentRouteRequestDto {
                from_entity_id: "operator".into(),
                target_entity_id: Some("agent_hall:custom-watcher".into()),
                capability_query: None,
                subject: "Ping".into(),
                message: "Valid project".into(),
                project_id: Some("real-proj".into()),
                hop_depth: 0,
                visited_chain: vec![],
                wait_for_reply: false,
            },
        )
        .await;
        assert_eq!(ok_res.status, "delivered");

        live_rt.shutdown().await;
    }
}
