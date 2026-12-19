//! Typed mobile Guidelines read models and protocol mappers shared across UniFFI (`native`)
//! and pure-Rust consumers.
//!
//! Covers the 5 Guidelines viewer tabs over `/v1/rpc`:
//! - **Contexts** (`ListComposableContexts`)
//! - **System Prompts** (`ListSystemPrompts`)
//! - **Context Composition & Preview** (`InspectContextComposition`, `PreviewComposedContexts`)
//! - **Skills** (`ListAvailableSkills`, `GetSkillContent`)
//! - **Policies** (`GetRuntimePolicies`)

use anvil_protocol::{
    ContextCompositionReportDto, ContextExclusionItemDto, ContextSelectionItemDto,
    ContextTokenBreakdownDto, ProjectPolicySummaryDto, RuntimePoliciesDto, SkillContentDto,
    SystemPromptCatalogDto, SystemPromptCatalogEntryDto,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::MobileClientError;

fn default_true() -> bool {
    true
}

// ============================================================================
// Contexts (`ListComposableContexts`)
// ============================================================================

/// Built-in runtime Process Context capability specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProcessContextSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub directive: String,
    #[serde(default)]
    pub auto_tools: Vec<String>,
    #[serde(default)]
    pub injects_live_context: bool,
}

/// Application-level named Composable Context (Law, Guardrail, Guidance, or Capability).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileComposableContext {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub responsibility: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub target_models: Vec<String>,
    #[serde(default)]
    pub target_profiles: Vec<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub directive: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub bound_projects: Vec<String>,
    #[serde(default)]
    pub excluded_projects: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub auto_tools: Vec<String>,
    #[serde(default)]
    pub injects_live_context: bool,
    #[serde(default)]
    pub updated_at: String,
}

/// Complete catalog returned by `ClientRequest::ListComposableContexts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileContextsCatalog {
    #[serde(default)]
    pub contexts: Vec<MobileComposableContext>,
    #[serde(default)]
    pub process_contexts: Vec<MobileProcessContextSpec>,
    #[serde(default)]
    pub templates: Vec<MobileComposableContext>,
    #[serde(default)]
    pub driving_playbooks: Vec<MobileComposableContext>,
}

// ============================================================================
// System Prompts (`ListSystemPrompts`)
// ============================================================================

/// One verbatim system prompt entry in the Anvil prompt catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileSystemPromptEntry {
    pub id: String,
    pub building_id: String,
    pub building_label: String,
    pub role_id: String,
    pub title: String,
    pub category: String,
    pub source_crate: String,
    pub source_file: String,
    pub source_symbol: String,
    pub injection_channel: String,
    pub summary: String,
    pub prompt_text: String,
    pub chars: u64,
    pub estimated_tokens: u64,
    pub is_overridden: bool,
    pub override_version: u32,
    pub pinned_by_operator: bool,
    pub canonical_baseline: Option<String>,
    pub override_rationale: Option<String>,
    pub override_updated_by: Option<String>,
    pub override_updated_at_epoch_ms: Option<i64>,
}

/// Complete verbatim catalog of all system prompts across Anvil LLM buildings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileSystemPromptCatalog {
    pub entries: Vec<MobileSystemPromptEntry>,
    pub total_prompts: u32,
    pub total_chars: u64,
    pub total_estimated_tokens: u64,
    pub generated_at_epoch_ms: i64,
}

// ============================================================================
// Context Composition (`InspectContextComposition`) & Preview (`PreviewComposedContexts`)
// ============================================================================

/// One included piece of context in a pre-execution composition report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileContextSelectionItem {
    pub id: String,
    pub category: String,
    pub title: String,
    pub source: String,
    pub chars: u64,
    pub estimated_tokens: u64,
    pub selection_reason: String,
    pub preview: Option<String>,
    pub full_content: Option<String>,
    pub origin_kind: Option<String>,
    pub origin_label: Option<String>,
    pub origin_location: Option<String>,
    pub injection_channel: Option<String>,
    pub source_node_id: Option<String>,
}

/// One excluded candidate context item with its exclusion reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileContextExclusionItem {
    pub id: String,
    pub category: String,
    pub title: String,
    pub source: String,
    pub chars: u64,
    pub estimated_tokens: u64,
    pub exclusion_reason: String,
}

/// Token estimation breakdown across context composition buckets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileContextTokenBreakdown {
    pub kb_tokens: u64,
    pub project_history_tokens: u64,
    pub skills_tokens: u64,
    pub instructions_tokens: u64,
    pub conversations_tokens: u64,
    pub total_estimated_tokens: u64,
    pub excluded_estimated_tokens: u64,
}

/// Transparent pre-execution context composition report returned by `InspectContextComposition`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileContextCompositionReport {
    pub target_role: String,
    pub project_id: Option<String>,
    pub harness: Option<String>,
    pub context_policy: String,
    pub included_kb_docs: Vec<MobileContextSelectionItem>,
    pub project_history: Vec<MobileContextSelectionItem>,
    pub selected_skills: Vec<MobileContextSelectionItem>,
    pub active_instructions: Vec<MobileContextSelectionItem>,
    pub relevant_conversations: Vec<MobileContextSelectionItem>,
    pub excluded_context: Vec<MobileContextExclusionItem>,
    pub token_breakdown: MobileContextTokenBreakdown,
    pub composed_prompt_preview: String,
    pub repeated_unchanged_blocks: Vec<String>,
    pub repeated_unchanged_estimated_tokens: u64,
    pub stable_prefix_estimated_tokens: u64,
    pub tool_schema_estimated_tokens: u64,
    pub generated_at_epoch_ms: i64,
}

/// One active resolved context in a `PreviewComposedContexts` bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileResolvedComposedContext {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_label: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub responsibility: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub activation_source: String,
    #[serde(default)]
    pub resolved_targets: Vec<String>,
    #[serde(default)]
    pub target_models: Vec<String>,
    #[serde(default)]
    pub target_profiles: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub directive: String,
}

/// One skipped context in a `PreviewComposedContexts` bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileSkippedComposedContext {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub reason: String,
}

/// One composed skill reference and the layer(s) that activated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileComposedSkillRef {
    pub skill: String,
    #[serde(default)]
    pub sources: Vec<String>,
}

/// Effective composed context preview returned by `PreviewComposedContexts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileComposedContextsPreview {
    pub target_role: String,
    pub target_harness: Option<String>,
    pub target_model: Option<String>,
    pub target_profile: Option<String>,
    pub project_id: Option<String>,
    pub active: Vec<MobileResolvedComposedContext>,
    pub skipped: Vec<MobileSkippedComposedContext>,
    pub composed_skills: Vec<MobileComposedSkillRef>,
    pub has_guardrails: bool,
    pub has_laws: bool,
    pub prompt_markdown: String,
    pub context_policy: String,
    pub isolation_summary: Option<String>,
    pub repo_root_instructions_present: bool,
    pub repo_root_instructions_preview: Option<String>,
    pub project_preview_url: Option<String>,
    pub project_launch_hint: Option<String>,
}

// ============================================================================
// Skills (`ListAvailableSkills`, `GetSkillContent`)
// ============================================================================

/// Read-only skill catalog entry returned by `ListAvailableSkills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileAvailableSkill {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub path: String,
}

/// Full readable `SKILL.md` body returned by `GetSkillContent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileSkillContent {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
    pub content_md: String,
    pub chars: u64,
    pub estimated_tokens: u64,
    pub truncated: bool,
}

// ============================================================================
// Policies (`GetRuntimePolicies`)
// ============================================================================

/// Leader ops code execution policy summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileOpsPolicySummary {
    pub mode: String,
    pub require_cluster_token_for_remote: bool,
    pub max_timeout_secs: u64,
    pub default_timeout_secs: u64,
    pub max_output_bytes: u64,
    pub max_concurrent: u32,
    pub allowed_languages: Vec<String>,
    pub available_interpreters: Vec<String>,
    pub custom_authorizer_attached: bool,
}

/// Message burst coalescing & checkpoint cadence policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileBurstPolicySummary {
    pub quiet_window_ms: u64,
    pub max_window_ms: u64,
    pub max_messages: u32,
    pub checkpoint_interval_secs: u64,
}

/// Goal Director & Quota Strategist pacing policy summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileGoalDirectorPolicySummary {
    pub enabled: bool,
    pub veto_window_secs: u64,
    pub evaluation_interval_secs: u64,
    pub idle_grace_secs: u64,
    pub reserve_floor_percent: f64,
    pub final_reserve_floor_percent: f64,
    pub max_concurrent_goal_runs: u32,
    pub allow_busy_projects: bool,
    pub pacing_mode: String,
    pub cram_window_hours: u64,
    pub ramp_speed_multiplier: f64,
    pub target_landing_buffer_hours: u64,
    pub entropy_ceiling: String,
    pub last_decision_summary: Option<String>,
}

/// Inbox Steward curation policy summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxStewardPolicySummary {
    pub enabled: bool,
    pub min_sweep_interval_secs: u64,
    pub coalesce_window_ms: u64,
    pub max_entries_per_pass: u32,
    pub allow_auto_approve_reviews: bool,
    pub topic_reask_cooldown_hours: u64,
    pub pre_triage_model: Option<String>,
}

/// Background cluster telemetry threshold policy summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileTelemetryWatchPolicySummary {
    pub enabled: bool,
    pub resource_poll_secs: u64,
    pub quota_poll_secs: u64,
    pub quota_remaining_warn_percent: f64,
    pub disk_free_warn_percent: f64,
    pub mem_used_warn_percent: f64,
    pub cpu_used_warn_percent: f64,
    pub consecutive_samples_required: u8,
    pub cooldown_secs: u64,
    pub disk_cleanup_on_low_disk: bool,
}

/// Automatic drain-safe peer rollout policy summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileClusterUpdatePolicySummary {
    pub auto_update_enabled: bool,
    pub drain_timeout_secs: u64,
    pub health_verify_timeout_secs: u64,
    pub max_concurrent_peers: u32,
    pub cooldown_after_failure_secs: u64,
    pub allow_downgrade: bool,
}

/// Per-project isolation, model lock, machine lock, and worktree policy summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileProjectPolicySummary {
    pub project_id: String,
    pub project_name: String,
    pub context_policy: String,
    pub isolation_summary: String,
    pub preferred_harness: String,
    pub preferred_model: String,
    pub strict_model_lock: bool,
    pub coding_min_tier: Option<String>,
    pub non_coding_flexible: bool,
    pub machine_locked: bool,
    pub builder_paused: bool,
    pub desired_worktree_limit: u8,
    pub attached_contexts: Vec<String>,
    pub disabled_contexts: Vec<String>,
    pub default_skills: Vec<String>,
    pub focus_rank: Option<u32>,
}

/// Consolidated read-only snapshot of active Leader ops, cluster, runtime, and project policies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileRuntimePolicies {
    pub leader_node_id: String,
    pub leader_node_label: String,
    pub failover_policy: String,
    pub cluster_health: String,
    pub ops_policy: MobileOpsPolicySummary,
    pub burst_config: MobileBurstPolicySummary,
    pub goal_director: MobileGoalDirectorPolicySummary,
    pub inbox_steward: MobileInboxStewardPolicySummary,
    pub telemetry_watch: MobileTelemetryWatchPolicySummary,
    pub cluster_update_policy: Option<MobileClusterUpdatePolicySummary>,
    pub projects: Vec<MobileProjectPolicySummary>,
    pub generated_at_epoch_ms: i64,
}

// ============================================================================
// Wire -> Mobile Mapping & Decoding Helpers
// ============================================================================

pub fn decode_contexts_catalog(val: Value) -> Result<MobileContextsCatalog, MobileClientError> {
    serde_json::from_value(val).map_err(|e| MobileClientError::Protocol {
        message: format!("decode composable contexts catalog: {e}"),
    })
}

pub fn decode_available_skills(val: Value) -> Result<Vec<MobileAvailableSkill>, MobileClientError> {
    let arr = val.get("skills").cloned().unwrap_or(val);
    serde_json::from_value(arr).map_err(|e| MobileClientError::Protocol {
        message: format!("decode available skills: {e}"),
    })
}

#[derive(Deserialize)]
struct RawPreviewBundle {
    #[serde(default)]
    target_role: String,
    #[serde(default)]
    target_harness: Option<String>,
    #[serde(default)]
    target_model: Option<String>,
    #[serde(default)]
    target_profile: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    active: Vec<MobileResolvedComposedContext>,
    #[serde(default)]
    skipped: Vec<MobileSkippedComposedContext>,
    #[serde(default)]
    composed_skills: Vec<MobileComposedSkillRef>,
    #[serde(default)]
    has_guardrails: bool,
    #[serde(default)]
    has_laws: bool,
    #[serde(default)]
    prompt_markdown: String,
}

#[derive(Deserialize)]
struct RawPreviewEnvelope {
    bundle: RawPreviewBundle,
    #[serde(default)]
    context_policy: String,
    #[serde(default)]
    isolation_summary: Option<String>,
    #[serde(default)]
    repo_root_instructions_present: bool,
    #[serde(default)]
    repo_root_instructions_preview: Option<String>,
    #[serde(default)]
    project_preview_url: Option<String>,
    #[serde(default)]
    project_launch_hint: Option<String>,
}

pub fn decode_composed_contexts_preview(
    val: Value,
) -> Result<MobileComposedContextsPreview, MobileClientError> {
    let env: RawPreviewEnvelope =
        serde_json::from_value(val).map_err(|e| MobileClientError::Protocol {
            message: format!("decode preview composed contexts: {e}"),
        })?;
    Ok(MobileComposedContextsPreview {
        target_role: env.bundle.target_role,
        target_harness: env.bundle.target_harness,
        target_model: env.bundle.target_model,
        target_profile: env.bundle.target_profile,
        project_id: env.bundle.project_id,
        active: env.bundle.active,
        skipped: env.bundle.skipped,
        composed_skills: env.bundle.composed_skills,
        has_guardrails: env.bundle.has_guardrails,
        has_laws: env.bundle.has_laws,
        prompt_markdown: env.bundle.prompt_markdown,
        context_policy: env.context_policy,
        isolation_summary: env.isolation_summary,
        repo_root_instructions_present: env.repo_root_instructions_present,
        repo_root_instructions_preview: env.repo_root_instructions_preview,
        project_preview_url: env.project_preview_url,
        project_launch_hint: env.project_launch_hint,
    })
}

pub fn map_system_prompt_catalog(dto: SystemPromptCatalogDto) -> MobileSystemPromptCatalog {
    MobileSystemPromptCatalog {
        entries: dto
            .entries
            .into_iter()
            .map(map_system_prompt_entry)
            .collect(),
        total_prompts: dto.total_prompts as u32,
        total_chars: dto.total_chars as u64,
        total_estimated_tokens: dto.total_estimated_tokens,
        generated_at_epoch_ms: dto.generated_at.timestamp_millis(),
    }
}

fn map_system_prompt_entry(dto: SystemPromptCatalogEntryDto) -> MobileSystemPromptEntry {
    MobileSystemPromptEntry {
        id: dto.id,
        building_id: dto.building_id,
        building_label: dto.building_label,
        role_id: dto.role_id,
        title: dto.title,
        category: dto.category,
        source_crate: dto.source_crate,
        source_file: dto.source_file,
        source_symbol: dto.source_symbol,
        injection_channel: dto.injection_channel,
        summary: dto.summary,
        prompt_text: dto.prompt_text,
        chars: dto.chars as u64,
        estimated_tokens: dto.estimated_tokens,
        is_overridden: dto.is_overridden,
        override_version: dto.override_version,
        pinned_by_operator: dto.pinned_by_operator,
        canonical_baseline: dto.canonical_baseline,
        override_rationale: dto.override_rationale,
        override_updated_by: dto.override_updated_by,
        override_updated_at_epoch_ms: dto.override_updated_at.map(|t| t.timestamp_millis()),
    }
}

pub fn map_context_composition_report(
    dto: ContextCompositionReportDto,
) -> MobileContextCompositionReport {
    MobileContextCompositionReport {
        target_role: dto.target_role,
        project_id: dto.project_id,
        harness: dto.harness,
        context_policy: dto.context_policy,
        included_kb_docs: dto
            .included_kb_docs
            .into_iter()
            .map(map_context_selection_item)
            .collect(),
        project_history: dto
            .project_history
            .into_iter()
            .map(map_context_selection_item)
            .collect(),
        selected_skills: dto
            .selected_skills
            .into_iter()
            .map(map_context_selection_item)
            .collect(),
        active_instructions: dto
            .active_instructions
            .into_iter()
            .map(map_context_selection_item)
            .collect(),
        relevant_conversations: dto
            .relevant_conversations
            .into_iter()
            .map(map_context_selection_item)
            .collect(),
        excluded_context: dto
            .excluded_context
            .into_iter()
            .map(map_context_exclusion_item)
            .collect(),
        token_breakdown: map_context_token_breakdown(dto.token_breakdown),
        composed_prompt_preview: dto.composed_prompt_preview,
        repeated_unchanged_blocks: dto.repeated_unchanged_blocks,
        repeated_unchanged_estimated_tokens: dto.repeated_unchanged_estimated_tokens,
        stable_prefix_estimated_tokens: dto.stable_prefix_estimated_tokens,
        tool_schema_estimated_tokens: dto.tool_schema_estimated_tokens,
        generated_at_epoch_ms: dto.generated_at.timestamp_millis(),
    }
}

fn map_context_selection_item(dto: ContextSelectionItemDto) -> MobileContextSelectionItem {
    MobileContextSelectionItem {
        id: dto.id,
        category: dto.category,
        title: dto.title,
        source: dto.source,
        chars: dto.chars as u64,
        estimated_tokens: dto.estimated_tokens,
        selection_reason: dto.selection_reason,
        preview: dto.preview,
        full_content: dto.full_content,
        origin_kind: dto.origin_kind,
        origin_label: dto.origin_label,
        origin_location: dto.origin_location,
        injection_channel: dto.injection_channel,
        source_node_id: dto.source_node_id,
    }
}

fn map_context_exclusion_item(dto: ContextExclusionItemDto) -> MobileContextExclusionItem {
    MobileContextExclusionItem {
        id: dto.id,
        category: dto.category,
        title: dto.title,
        source: dto.source,
        chars: dto.chars as u64,
        estimated_tokens: dto.estimated_tokens,
        exclusion_reason: dto.exclusion_reason,
    }
}

fn map_context_token_breakdown(dto: ContextTokenBreakdownDto) -> MobileContextTokenBreakdown {
    MobileContextTokenBreakdown {
        kb_tokens: dto.kb_tokens,
        project_history_tokens: dto.project_history_tokens,
        skills_tokens: dto.skills_tokens,
        instructions_tokens: dto.instructions_tokens,
        conversations_tokens: dto.conversations_tokens,
        total_estimated_tokens: dto.total_estimated_tokens,
        excluded_estimated_tokens: dto.excluded_estimated_tokens,
    }
}

pub fn map_skill_content(dto: SkillContentDto) -> MobileSkillContent {
    MobileSkillContent {
        name: dto.name,
        description: dto.description,
        source: dto.source,
        path: dto.path,
        content_md: dto.content_md,
        chars: dto.chars as u64,
        estimated_tokens: dto.estimated_tokens,
        truncated: dto.truncated,
    }
}

pub fn map_runtime_policies(dto: RuntimePoliciesDto) -> MobileRuntimePolicies {
    MobileRuntimePolicies {
        leader_node_id: dto.leader_node_id.to_string(),
        leader_node_label: dto.leader_node_label,
        failover_policy: dto.failover_policy.as_str().to_string(),
        cluster_health: dto.cluster_health.as_str().to_string(),
        ops_policy: MobileOpsPolicySummary {
            mode: dto.ops_policy.mode.as_str().to_string(),
            require_cluster_token_for_remote: dto.ops_policy.require_cluster_token_for_remote,
            max_timeout_secs: dto.ops_policy.max_timeout_secs,
            default_timeout_secs: dto.ops_policy.default_timeout_secs,
            max_output_bytes: dto.ops_policy.max_output_bytes as u64,
            max_concurrent: dto.ops_policy.max_concurrent as u32,
            allowed_languages: dto
                .ops_policy
                .allowed_languages
                .into_iter()
                .map(|l| l.as_str().to_string())
                .collect(),
            available_interpreters: dto
                .ops_policy
                .available_interpreters
                .into_iter()
                .map(|l| l.as_str().to_string())
                .collect(),
            custom_authorizer_attached: dto.ops_policy.custom_authorizer_attached,
        },
        burst_config: MobileBurstPolicySummary {
            quiet_window_ms: dto.burst_config.quiet_window_ms,
            max_window_ms: dto.burst_config.max_window_ms,
            max_messages: dto.burst_config.max_messages as u32,
            checkpoint_interval_secs: dto.burst_config.checkpoint_interval_secs,
        },
        goal_director: MobileGoalDirectorPolicySummary {
            enabled: dto.goal_director.enabled,
            veto_window_secs: dto.goal_director.veto_window_secs,
            evaluation_interval_secs: dto.goal_director.evaluation_interval_secs,
            idle_grace_secs: dto.goal_director.idle_grace_secs,
            reserve_floor_percent: dto.goal_director.reserve_floor_percent,
            final_reserve_floor_percent: dto.goal_director.final_reserve_floor_percent,
            max_concurrent_goal_runs: dto.goal_director.max_concurrent_goal_runs,
            allow_busy_projects: dto.goal_director.allow_busy_projects,
            pacing_mode: dto.goal_director.pacing_mode.as_str().to_string(),
            cram_window_hours: dto.goal_director.cram_window_hours,
            ramp_speed_multiplier: dto.goal_director.ramp_speed_multiplier,
            target_landing_buffer_hours: dto.goal_director.target_landing_buffer_hours,
            entropy_ceiling: dto.goal_director.entropy_ceiling.as_str().to_string(),
            last_decision_summary: dto.goal_director.last_decision_summary,
        },
        inbox_steward: MobileInboxStewardPolicySummary {
            enabled: dto.inbox_steward.enabled,
            min_sweep_interval_secs: dto.inbox_steward.min_sweep_interval_secs,
            coalesce_window_ms: dto.inbox_steward.coalesce_window_ms,
            max_entries_per_pass: dto.inbox_steward.max_entries_per_pass as u32,
            allow_auto_approve_reviews: dto.inbox_steward.allow_auto_approve_reviews,
            topic_reask_cooldown_hours: dto.inbox_steward.topic_reask_cooldown_hours,
            pre_triage_model: dto.inbox_steward.pre_triage_model,
        },
        telemetry_watch: MobileTelemetryWatchPolicySummary {
            enabled: dto.telemetry_watch.enabled,
            resource_poll_secs: dto.telemetry_watch.resource_poll_secs,
            quota_poll_secs: dto.telemetry_watch.quota_poll_secs,
            quota_remaining_warn_percent: dto.telemetry_watch.quota_remaining_warn_percent,
            disk_free_warn_percent: dto.telemetry_watch.disk_free_warn_percent,
            mem_used_warn_percent: dto.telemetry_watch.mem_used_warn_percent,
            cpu_used_warn_percent: dto.telemetry_watch.cpu_used_warn_percent,
            consecutive_samples_required: dto.telemetry_watch.consecutive_samples_required,
            cooldown_secs: dto.telemetry_watch.cooldown_secs,
            disk_cleanup_on_low_disk: dto.telemetry_watch.disk_cleanup_on_low_disk,
        },
        cluster_update_policy: dto.cluster_update_policy.map(|u| {
            MobileClusterUpdatePolicySummary {
                auto_update_enabled: u.auto_update_enabled,
                drain_timeout_secs: u.drain_timeout_secs,
                health_verify_timeout_secs: u.health_verify_timeout_secs,
                max_concurrent_peers: u.max_concurrent_peers as u32,
                cooldown_after_failure_secs: u.cooldown_after_failure_secs,
                allow_downgrade: u.allow_downgrade,
            }
        }),
        projects: dto
            .projects
            .into_iter()
            .map(map_project_policy_summary)
            .collect(),
        generated_at_epoch_ms: dto.generated_at.timestamp_millis(),
    }
}

fn map_project_policy_summary(dto: ProjectPolicySummaryDto) -> MobileProjectPolicySummary {
    MobileProjectPolicySummary {
        project_id: dto.project_id,
        project_name: dto.project_name,
        context_policy: dto.context_policy,
        isolation_summary: dto.isolation_summary,
        preferred_harness: dto.preferred_harness,
        preferred_model: dto.preferred_model,
        strict_model_lock: dto.strict_model_lock,
        coding_min_tier: dto.coding_min_tier,
        non_coding_flexible: dto.non_coding_flexible,
        machine_locked: dto.machine_locked,
        builder_paused: dto.builder_paused,
        desired_worktree_limit: dto.desired_worktree_limit,
        attached_contexts: dto.attached_contexts,
        disabled_contexts: dto.disabled_contexts,
        default_skills: dto.default_skills,
        focus_rank: dto.focus_rank,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_contexts_preview_and_skills_payloads() {
        let catalog = decode_contexts_catalog(json!({
            "process_contexts": [{
                "id": "project-stacks",
                "name": "Project Stacks Context",
                "short_label": "STACKS",
                "description": "Live stack visibility",
                "directive": "Inspect stacks",
                "auto_tools": [],
                "injects_live_context": true
            }],
            "contexts": [{
                "id": "direct-to-master",
                "name": "Direct-to-Master Delivery",
                "short_label": "MASTER",
                "description": "Push linearly to master",
                "kind": "law",
                "responsibility": "delivery_and_git",
                "scope": "global",
                "targets": ["auto"],
                "priority": 70,
                "directive": "Commit directly to master",
                "skills": ["lean4-spec"],
                "enabled": true,
                "builtin": false,
                "origin": "operator"
            }],
            "templates": [],
            "driving_playbooks": []
        }))
        .expect("decode contexts catalog");
        assert_eq!(catalog.process_contexts.len(), 1);
        assert_eq!(catalog.contexts.len(), 1);
        assert_eq!(catalog.contexts[0].id, "direct-to-master");
        assert_eq!(catalog.contexts[0].skills, vec!["lean4-spec"]);

        let preview = decode_composed_contexts_preview(json!({
            "bundle": {
                "target_role": "builders",
                "target_harness": "codex",
                "target_model": "gpt-6.3-astra",
                "project_id": "anvil-agents",
                "active": [{
                    "id": "direct-to-master",
                    "name": "Direct-to-Master Delivery",
                    "short_label": "MASTER",
                    "kind": "law",
                    "responsibility": "delivery_and_git",
                    "scope": "global",
                    "priority": 70,
                    "activation_source": "global",
                    "resolved_targets": ["builders"],
                    "skills": ["lean4-spec"],
                    "origin": "operator",
                    "directive": "Commit directly to master"
                }],
                "skipped": [{
                    "id": "qa-only",
                    "name": "QA Only",
                    "kind": "guidance",
                    "reason": "role mismatch"
                }],
                "composed_skills": [{
                    "skill": "lean4-spec",
                    "sources": ["context:direct-to-master"]
                }],
                "has_guardrails": false,
                "has_laws": true,
                "prompt_markdown": "## LAWS\nCommit directly to master"
            },
            "context_policy": "strict",
            "isolation_summary": "codex: isolated",
            "repo_root_instructions_present": false
        }))
        .expect("decode preview");
        assert_eq!(preview.target_role, "builders");
        assert_eq!(preview.active.len(), 1);
        assert_eq!(preview.skipped.len(), 1);
        assert_eq!(preview.composed_skills.len(), 1);
        assert!(preview.has_laws);
        assert_eq!(preview.context_policy, "strict");

        let skills = decode_available_skills(json!({
            "skills": [{
                "name": "lean4-spec",
                "description": "Verify Lean proofs",
                "source": "project:.anvil/skills",
                "path": "/repo/.anvil/skills/lean4-spec/SKILL.md"
            }]
        }))
        .expect("decode skills");
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "lean4-spec");
    }
}
