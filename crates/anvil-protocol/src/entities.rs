//! Canonical protocol DTOs for the unified Agent Entity Directory, explicit agent privileges,
//! hot-reloadable system prompt overrides with versioned history, inter-agent router comms,
//! and custom entity forging.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autonomy::SettingActor;

/// Explicit high-trust capability privilege granted to an agent entity.
///
/// Enforced strictly on the daemon runtime — an autonomous agent can NEVER self-grant
/// privileges (only the human operator or a built-in system policy may assign them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPrivilege {
    /// Permitted to hot-patch another agent's system prompt or context override under bounded
    /// `AutonomyEngine` guardrails (evidence + cooldown + rollback; operator-pinned prompts still
    /// require human approval).
    MutateAgentPrompts,
    /// Permitted to dock structured self-improvement work packets onto the backing `anvil-agents`
    /// Project Manager stack when verified code/harness regressions or inefficiencies occur.
    DispatchSelfImprovement,
    /// Permitted to send/confer messages to other agents via the central Inter-Agent Router.
    RouteInterAgentComms,
    /// Permitted to forge new custom Agent Hall entities (never allowed to grant
    /// `MutateAgentPrompts` or `DispatchSelfImprovement` without human confirmation).
    ForgeCustomEntities,
}

impl AgentPrivilege {
    pub const ALL: &'static [Self] = &[
        Self::MutateAgentPrompts,
        Self::DispatchSelfImprovement,
        Self::RouteInterAgentComms,
        Self::ForgeCustomEntities,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MutateAgentPrompts => "mutate_agent_prompts",
            Self::DispatchSelfImprovement => "dispatch_self_improvement",
            Self::RouteInterAgentComms => "route_inter_agent_comms",
            Self::ForgeCustomEntities => "forge_custom_entities",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::MutateAgentPrompts => "Prompt Mutation",
            Self::DispatchSelfImprovement => "Self-Improvement",
            Self::RouteInterAgentComms => "Inter-Agent Comms",
            Self::ForgeCustomEntities => "Entity Forge",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::MutateAgentPrompts => {
                "Hot-patch another agent's system prompt on adverse actions under AutonomyEngine bounds (evidence, cooldown, 1-click revert; operator-pinned prompts require approval)."
            }
            Self::DispatchSelfImprovement => {
                "Dock structured self-improvement packets onto the backing `anvil-agents` Project Manager stack when glaring errors or inefficiencies occur."
            }
            Self::RouteInterAgentComms => {
                "Send messages and confer with other agents through the central Inter-Agent Router."
            }
            Self::ForgeCustomEntities => {
                "Create new reusable custom Agent Hall entities (scoped tools/prompts; cannot self-escalate privileged flags)."
            }
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mutate_agent_prompts" | "prompt_mutation" | "patch_prompts" | "prompts" => {
                Some(Self::MutateAgentPrompts)
            }
            "dispatch_self_improvement" | "self_improve" | "self_improvement" => {
                Some(Self::DispatchSelfImprovement)
            }
            "route_inter_agent_comms" | "inter_agent_comms" | "agent_comms" | "comms" => {
                Some(Self::RouteInterAgentComms)
            }
            "forge_custom_entities" | "entity_forge" | "create_entities" | "forge" => {
                Some(Self::ForgeCustomEntities)
            }
            _ => None,
        }
    }
}

/// Active hot-reloadable override for a canonical system prompt (`prompt_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptOverrideDto {
    pub prompt_id: String,
    pub override_text: String,
    /// Short SHA-256 hex digest of the canonical Rust baseline prompt when this override was saved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub baseline_hash: String,
    pub version: u32,
    /// When `true`, autonomous privileged agents CANNOT overwrite this prompt without explicit
    /// human operator approval (Tier-2 approval grant).
    #[serde(default)]
    pub pinned_by_operator: bool,
    pub updated_by: SettingActor,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Historical revision record for a system prompt override (supports instant 1-click rollback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptOverrideRevisionDto {
    pub revision_id: String,
    pub prompt_id: String,
    pub version: u32,
    /// `None` indicates revert back to canonical built-in Rust prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
    #[serde(default)]
    pub pinned_by_operator: bool,
    pub actor: SettingActor,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Result returned when an operator or privileged agent attempts to mutate a system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptMutationOutcomeDto {
    /// `"applied"` | `"approval_required"` | `"reverted"` | `"rejected"`
    pub status: String,
    pub prompt_id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_override: Option<PromptOverrideDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
}

/// Unified descriptor representing ANY agent entity in Anvil (control-plane LLM buildings,
/// Efficiency Architect, per-project Project Managers & Coding Builders, Shared Agent Hall
/// specialists/triers/producers, and user/agent-forged custom entities).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEntityDescriptorDto {
    /// Canonical stable ID (`"categorizer"`, `"system_ops"`, `"efficiency_architect"`,
    /// `"project_manager:anvil-agents"`, `"builder:anvil-agents"`, `"agent_hall:videographer"`, etc.).
    pub entity_id: String,
    pub display_name: String,
    /// `"control_plane"` | `"efficiency_architect"` | `"project_manager"` | `"builder"` | `"agent_hall"` | `"custom"`
    pub category: String,
    /// Canonical role for `InspectContextComposition` (e.g. `"system_ops"`, `"project_manager"`, `"builder"`, `"specialist"`).
    pub role_id: String,
    /// Matching Iso building ID for `InspectBuildingExecution` (e.g. `"lane_ops"`, `"project:anvil-agents"`, `"builder:anvil-agents"`, `"agent_hall:videographer"`).
    pub building_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_profile_id: Option<String>,
    /// Short tactical glyph/tag shown on the Forge Deck game menu (`"SYS"`, `"EFF"`, `"PM"`, `"BLD"`, `"CAT"`, etc.).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_glyph: String,
    /// Hex accent color for this unit card (`#10b981`, `#38bdf8`, `#f59e0b`, etc.).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub accent_color: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default)]
    pub privileges: Vec<AgentPrivilege>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    /// Operator-attached entity-specific tools (with per-entity usage context) bound exclusively
    /// to this entity (e.g. `self_update_from_source` attached to `project_manager:anvil-agents`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_tools: Vec<EntityAttachedToolDto>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub process_contexts: Vec<String>,
    /// Prompt IDs in `ListSystemPrompts` / `PromptOverrideDto` owned by this entity.
    #[serde(default)]
    pub prompt_ids: Vec<String>,
    #[serde(default)]
    pub has_prompt_override: bool,
    #[serde(default)]
    pub prompt_pinned_by_operator: bool,
    /// `"idle"` | `"running"` | `"error"` | `"disabled"`
    #[serde(default)]
    pub live_status: String,
    #[serde(default)]
    pub recent_runs: usize,
    #[serde(default)]
    pub recent_errors: usize,
    #[serde(default)]
    pub avg_cache_hit_pct: f64,
    #[serde(default)]
    pub total_recent_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub removable: bool,
}

/// Complete live directory of every agent entity known to the cluster & Inter-Agent Router.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentDirectoryDto {
    #[serde(default)]
    pub entities: Vec<AgentEntityDescriptorDto>,
    /// Canonical catalog of built-in attachable runtime tools that operators can attach to any
    /// entity with custom usage context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtin_attachable_tools: Vec<BuiltinAttachedToolCatalogEntryDto>,
    pub generated_at: DateTime<Utc>,
}

/// Execution backend for an operator-attached, entity-scoped tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntityAttachedToolKind {
    /// Built-in runtime handler registered in Anvil's canonical attachable-tool registry
    /// (e.g. `handler_id = "self_update_from_source"`).
    Builtin {
        handler_id: String,
        #[serde(default)]
        config: Value,
    },
    /// Operator-configured command/script tool scoped to the entity's project workspace.
    /// Executed directly via `Command::new(command).args(args)` (no shell interpolation), passing
    /// validated JSON arguments via `ANVIL_TOOL_ARGS_JSON` and safe `ANVIL_ARG_*` env vars.
    Command {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default = "default_attached_command_timeout_secs")]
        timeout_secs: u64,
        #[serde(default)]
        detached: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parameters_schema: Option<Value>,
    },
}

/// Durable attachment binding one specialized tool + rich usage context exclusively to a single
/// agent entity (e.g. `project_manager:anvil-agents`).
///
/// Security invariant: only the human operator (`SettingActor::Operator`) or a built-in default
/// seed may attach, modify, toggle, or remove entity tools — autonomous agents can NEVER
/// self-attach or edit executable tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityAttachedToolDto {
    /// Stable snake_case tool name exposed in the entity's LLM tool schema.
    pub tool_name: String,
    /// Target entity ID (e.g. `project_manager:anvil-agents`).
    pub entity_id: String,
    /// Human-friendly display title shown in Studio Cockpit.
    pub display_name: String,
    /// Concise tool schema description passed to the model.
    pub description: String,
    /// Rich Markdown/plain-text guidance injected ONLY into this entity's system prompt explaining
    /// when and how to invoke the tool, safety rules, and coordination workflows.
    #[serde(default)]
    pub usage_context: String,
    /// Execution backend (`builtin` or `command`).
    pub backend: EntityAttachedToolKind,
    /// PM trigger scopes where this tool is exposed (`"full"`, `"checkpoint"`, `"stack_dispatch"`).
    /// Empty defaults to `["full", "checkpoint"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Whether the attachment is currently active for this entity.
    #[serde(default = "default_true_entities")]
    pub enabled: bool,
    /// `true` when seeded by a built-in default attachment policy (operator can still edit/disable/delete).
    #[serde(default)]
    pub builtin_default: bool,
    pub updated_by: SettingActor,
    pub updated_at: DateTime<Utc>,
}

/// Operator request payload to attach or update one entity-scoped tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertEntityAttachedToolRequestDto {
    pub entity_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub usage_context: String,
    pub backend: EntityAttachedToolKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default = "default_true_entities")]
    pub enabled: bool,
}

/// Catalog metadata for a built-in attachable runtime tool handler available to attach to any entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinAttachedToolCatalogEntryDto {
    pub handler_id: String,
    pub default_tool_name: String,
    pub display_name: String,
    pub description: String,
    pub default_usage_context: String,
    pub parameters_schema: Value,
    #[serde(default)]
    pub default_scopes: Vec<String>,
}

/// Request sent through the central hybrid Inter-Agent Router / Switchboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterAgentRouteRequestDto {
    /// Sender entity ID (or `"operator"` when sent from the Game Menu UI).
    pub from_entity_id: String,
    /// Explicit recipient entity ID for 0-LLM direct directory routing. When `None`, the router
    /// evaluates `capability_query` + `message` via Decisions API / Jev (or smart fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_entity_id: Option<String>,
    /// Problem/capability description used when `target_entity_id` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_query: Option<String>,
    pub subject: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Current hop depth (router hard-caps at `MAX_INTER_AGENT_HOPS = 3` to prevent loops).
    #[serde(default)]
    pub hop_depth: u8,
    /// Prior visited entities on this chain for deterministic cycle detection (`A -> B -> A`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visited_chain: Vec<String>,
    /// When `true`, wait for an immediate diagnostic/consult reply where supported.
    #[serde(default = "default_true_entities")]
    pub wait_for_reply: bool,
}

/// Durable log entry of one routed inter-agent message & outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterAgentMessageDto {
    pub msg_id: String,
    pub from_entity_id: String,
    pub to_entity_id: String,
    /// `"direct"` | `"decisions_api"` | `"heuristic_directory"` | `"llm_router"`
    pub routing_mode: String,
    pub routing_reason: String,
    pub subject: String,
    pub payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_summary: Option<String>,
    #[serde(default)]
    pub hop_depth: u8,
    /// `"answered"` | `"delivered"` | `"blocked_loop"` | `"blocked_privilege"` | `"failed"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// Request to forge a new reusable custom agent entity from Studio Game Menu, Chat, or a
/// privileged agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCustomEntityRequestDto {
    /// Optional slug ID (auto-derived from `name` if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub description: String,
    /// `"specialist"` | `"human_trier"` | `"artifact_producer"` (defaults to `"specialist"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// Focused system/job instructions defining this entity's behavior.
    pub job_instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_glyph: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_contexts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub privileges: Vec<AgentPrivilege>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
}

fn default_true_entities() -> bool {
    true
}

fn default_attached_command_timeout_secs() -> u64 {
    300
}
